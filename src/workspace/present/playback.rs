//! 放映时逐步播放时序图：什么时候打开播放器、走完以后去哪里。播放器本身见 `overlays/diagram_player.rs`。
//!
//! 一页先照常完整显示；作者勾选过的图（源码里有 `%% play`）在按「下一步」时自动进入播放，走完接着往下。
//! 没勾选的按 R 或工具栏按钮才播放。同一页还有轮播图时，按在文档里的先后顺序来。

use std::ops::Range;

use gpui_kit::{AppContext, Context, Entity};

use crate::markdown::richtext::RichBlock;
use crate::media::mermaid_engine::{Playback, plays_in_slides};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::overlays::diagram_player::{DiagramPlayer, PlayerLayout};

use super::ink::PresentTool;
use super::toolbar::{BAR_H, corner_edges};
use super::{Presentation, ViewportLayout};

/// 播放器上的笔迹记在这一「页」，和各页的分开
pub(super) const PLAYER_INK: usize = usize::MAX;

#[derive(Default)]
pub(super) struct SlidePlayback {
    player: Option<Entity<DiagramPlayer>>,
    /// 播的是哪一块，关掉以后再按 R 还是它
    block: Option<usize>,
    /// 手动打开的没勾选的图：播完接着播本页下一张能播放的，不管有没有勾选
    by_hand: bool,
    /// 这一页从第几块起还没播过
    from: usize,
    /// 已经从头到尾播完的，往回翻时再进去
    played: Vec<usize>,
    /// 这一页能播放的图：第几块、有没有勾选
    playable: Vec<(usize, bool)>,
    /// 笔迹对应的画面，变了就清掉
    turns: u64,
}

impl SlidePlayback {
    /// 开着的播放器，正在关的不算
    fn open(&self, cx: &gpui_kit::App) -> Option<&Entity<DiagramPlayer>> {
        self.player.as_ref().filter(|p| !p.read(cx).closing())
    }

    pub(super) fn is_open(&self, cx: &gpui_kit::App) -> bool {
        self.open(cx).is_some()
    }

    pub(super) fn player(&self) -> Option<&Entity<DiagramPlayer>> {
        self.player.as_ref()
    }

    /// 这一页有没有能播放的图
    pub(super) fn available(&self) -> bool {
        !self.playable.is_empty()
    }
}

pub(super) fn player_layout(layout: ViewportLayout) -> PlayerLayout {
    PlayerLayout { scale: layout.scale, bar_h: BAR_H, bottom: corner_edges(layout.scale).1 }
}

impl Presentation {
    /// 现在画的笔迹记在哪一页
    pub(super) fn ink_page(&self, cx: &gpui_kit::App) -> usize {
        if self.playback.is_open(cx) { PLAYER_INK } else { self.current }
    }
}

impl MarkdownWorkspace {
    fn slide_blocks(&self) -> Range<usize> {
        let Some(p) = self.presentation.as_ref() else { return 0..0 };
        p.slides.get(p.current).cloned().unwrap_or_default()
    }

    /// 换了页、文档变了：重新看这一页有哪些图能播放
    pub(super) fn refresh_playable(&mut self) {
        let blocks = self.slide_blocks();
        let Some(p) = self.presentation.as_mut() else { return };
        let playable = blocks
            .filter(|&i| p.shows(i))
            .filter_map(|i| match self.doc.blocks.get(i) {
                Some(b @ RichBlock::CodeBlock { code, .. }) if b.is_mermaid() && Playback::from_source(code).is_some() => {
                    Some((i, plays_in_slides(code)))
                }
                _ => None,
            })
            .collect();
        let player = p.playback.player.take();
        p.playback = SlidePlayback { playable, player, ..SlidePlayback::default() };
    }

    /// 关掉播放器，回到完整显示的页面
    pub(super) fn close_player(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.presentation.as_mut() else { return };
        if let Some(player) = p.playback.open(cx).cloned() {
            p.ink.finish();
            p.ink.clear_slide(PLAYER_INK);
            player.update(cx, |player, cx| player.close(cx));
            cx.notify();
        }
    }

    /// 按 Esc 关掉：再按下一步是接着往下，不会又进同一张图
    pub(super) fn leave_player(&mut self, cx: &mut Context<Self>) {
        self.close_player(cx);
        if let Some(p) = self.presentation.as_mut() {
            p.playback.from = p.playback.block.map_or(0, |b| b + 1);
            p.playback.by_hand = false;
        }
    }

    fn open_player(&mut self, block: usize, at_end: bool, cx: &mut Context<Self>) {
        let Some(RichBlock::CodeBlock { code, .. }) = self.doc.blocks.get(block) else { return };
        let Some(playback) = Playback::from_source(code) else { return };
        let source = code.clone();
        // 图自己没写标题时用它上面最近的标题
        let heading = self.doc.blocks[..block].iter().rev().find_map(|b| match b {
            RichBlock::Heading { content, .. } => Some(content.plain_text()),
            _ => None,
        });
        let Some(p) = self.presentation.as_mut() else { return };
        p.ink.finish();
        p.ink.clear_slide(PLAYER_INK);
        let (layout, focus) = (player_layout(p.layout), p.focus.clone());
        let player = cx.new(|cx| DiagramPlayer::new(source, heading.unwrap_or_default(), playback, at_end, layout, focus, cx));
        // 播放器里的动画、自动播放要带着放映层一起刷新（清笔迹、淡出后移除）
        cx.observe(&player, |_, _, cx| cx.notify()).detach();
        p.playback.player = Some(player);
        p.playback.block = Some(block);
        p.playback.turns = 0;
        cx.notify();
    }

    /// 按 R、点工具栏按钮：没开就打开，开着就交给 `f`
    pub(super) fn with_player_or_open(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut DiagramPlayer, &mut Context<DiagramPlayer>),
    ) {
        let Some(p) = self.presentation.as_mut() else { return };
        if let Some(player) = p.playback.open(cx).cloned() {
            player.update(cx, f);
            return;
        }
        let list = &p.playback.playable;
        let Some(&(block, marked)) = list.iter().find(|(b, _)| Some(*b) == p.playback.block).or(list.first()) else { return };
        p.playback.by_hand = !marked;
        self.open_player(block, false, cx);
    }

    /// 播放器开着时对它做点什么；没开返回 `false`
    pub(super) fn with_player(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut DiagramPlayer, &mut Context<DiagramPlayer>),
    ) -> bool {
        let Some(player) = self.presentation.as_ref().and_then(|p| p.playback.open(cx)).cloned() else { return false };
        player.update(cx, f);
        true
    }

    /// 在这一页里走一步：播放器、轮播图、要播放的图。都走完了返回 `false`，该换页了
    pub(super) fn step_inside_slide(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some(p) = self.presentation.as_ref() else { return false };
        let last_slide = p.current + 1 >= p.slides.len();
        if let (Some(player), Some(block)) = (p.playback.open(cx).cloned(), p.playback.block) {
            if player.update(cx, |player, cx| player.step(forward, cx)) {
                return true;
            }
            let Some(p) = self.presentation.as_mut() else { return false };
            if !forward {
                // 回到完整显示的页面；再按下一步还是先进这张图
                p.playback.from = block;
                p.playback.by_hand = false;
                self.close_player(cx);
                return true;
            }
            p.playback.from = block + 1;
            p.playback.played.push(block);
            if self.step_forward_inside(cx) {
                return true;
            }
            if last_slide {
                // 后面没有了：和翻到最后一页一样，停在最后一步
                if let Some(p) = self.presentation.as_mut() {
                    p.playback.from = block;
                    p.playback.played.pop();
                }
                return true;
            }
            return false;
        }
        if forward { self.step_forward_inside(cx) } else { self.step_back_inside(cx) }
    }

    fn step_forward_inside(&mut self, cx: &mut Context<Self>) -> bool {
        let blocks = self.slide_blocks();
        let Some(p) = self.presentation.as_ref() else { return false };
        let start = blocks.start.max(p.playback.from).min(blocks.end);
        let next = p.playback.playable.iter().find(|(b, marked)| *b >= start && (*marked || p.playback.by_hand));
        let next = next.map(|(b, _)| *b);
        // 这张图前面的轮播图先翻完
        if self.step_carousel(start..next.unwrap_or(blocks.end), true, cx) {
            self.close_player(cx);
            return true;
        }
        let Some(block) = next else { return false };
        self.open_player(block, false, cx);
        true
    }

    fn step_back_inside(&mut self, cx: &mut Context<Self>) -> bool {
        let blocks = self.slide_blocks();
        let Some(p) = self.presentation.as_mut() else { return false };
        let played = p.playback.played.last().copied();
        if self.step_carousel(played.map_or(blocks.start, |b| b + 1)..blocks.end, false, cx) {
            return true;
        }
        let Some(block) = played else { return false };
        if let Some(p) = self.presentation.as_mut() {
            p.playback.played.pop();
        }
        self.open_player(block, true, cx);
        true
    }

    /// 每帧渲染前：淡出完的播放器收掉，换了步骤就清掉播放器上的笔迹（图会滚动，留着对不上）
    pub(super) fn sync_player(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.presentation.as_mut() else { return };
        let Some(player) = p.playback.player.as_ref() else { return };
        let (gone, turns) = (player.read(cx).gone(), player.read(cx).turns());
        if turns != p.playback.turns {
            p.playback.turns = turns;
            p.ink.finish();
            p.ink.clear_slide(PLAYER_INK);
        }
        if gone {
            p.playback.player = None;
        }
    }

    /// 播放器开着时 Esc 该做什么：手里没有工具就关掉播放器
    pub(super) fn escape_closes_player(&self, cx: &gpui_kit::App) -> bool {
        self.presentation.as_ref().is_some_and(|p| p.ink.tool == PresentTool::Pointer && p.playback.is_open(cx))
    }
}
