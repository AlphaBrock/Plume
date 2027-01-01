//! 在放大查看的浮层里逐步播放时序图：写图时不进放映也能预览。
//! 播放器和放映共用（见 `diagram_player`），外框、开合与全屏动画和看图共用（见 `image_lightbox`）。

use gpui_kit::component::{ActiveTheme, h_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Entity, IntoElement, KeyDownEvent, ParentElement, Pixels, ScrollEvent, Size, Styled, Window, div, px,
};

use crate::markdown::richtext::RichBlock;
use crate::media::mermaid_engine::Playback;
use crate::ui::theme;
use crate::workspace::MarkdownWorkspace;

use super::diagram_player::{DiagramPlayer, PlayerLayout};
use super::image_lightbox::{LbColors, ViewerBody, lb_fullscreen_btn, lb_icon_btn};
use super::page_viewer::HEADER_H;

/// 画布这么大时按设计尺寸显示，小了大了跟着缩放；太小字看不清，所以有下限
const DESIGN: (f32, f32) = (1280., 800.);
const SCALE: (f32, f32) = (0.8, 1.6);
/// 右上角「全屏」「关闭」两个按钮占的宽度
const BUTTONS_W: f32 = 96.;

/// `size` 是浮层停稳以后的大小
fn layout(size: Size<Pixels>) -> PlayerLayout {
    let scale = (f32::from(size.width) / DESIGN.0).min(f32::from(size.height) / DESIGN.1).clamp(SCALE.0, SCALE.1);
    PlayerLayout {
        scale,
        // 标题和右上角的按钮在一条线上
        title_mid: HEADER_H / 2.,
        title_right: BUTTONS_W,
        bar_h: 42.,
        bottom: 14.,
        presenting: false,
    }
}

impl MarkdownWorkspace {
    /// 逐步播放文档里的一张时序图
    pub(in crate::workspace) fn open_diagram_player(&mut self, block_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.block_index_of(block_id) else { return };
        let Some(RichBlock::CodeBlock { code, .. }) = self.doc.blocks.get(index) else { return };
        let Some(playback) = Playback::from_source(code) else { return };
        let title = self.heading_above(index).unwrap_or_else(|| "Mermaid".into());
        let layout = layout(self.editor_area_bounds.get().size);
        let (source, focus) = (code.clone(), cx.focus_handle());
        let player = cx.new(|cx| DiagramPlayer::new(source, title, playback, false, layout, focus, cx));
        self.show_viewer(ViewerBody::Player(player), None, window, cx);
        self.viewer_opened_from(block_id);
    }

    /// 这一块上面最近的标题
    pub(in crate::workspace) fn heading_above(&self, index: usize) -> Option<String> {
        self.doc.blocks[..index]
            .iter()
            .rev()
            .find_map(|b| match b {
                RichBlock::Heading { content, .. } => Some(content.plain_text()),
                _ => None,
            })
            .filter(|title| !title.trim().is_empty())
    }

    /// `size` 是浮层这一帧的大小，`settled` 是动画停下来以后的大小：按后者排，动画期间不用每帧重画
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_player_viewer(
        &self,
        player: &Entity<DiagramPlayer>,
        size: Size<Pixels>,
        settled: Size<Pixels>,
        fullscreen: bool,
        radius: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = Self::locale(cx);
        let c = LbColors::for_theme(cx.theme().mode.is_dark(), theme::palette(cx).paper_bg);
        player.update(cx, |player, _| player.set_layout(layout(settled)));
        let wheel = player.clone();
        let keys = player.clone();
        div()
            .id("player-viewer")
            .track_focus(player.read(cx).focus())
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(px(radius))
            .bg(c.canvas)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.on_player_viewer_key(&keys, event, fullscreen, window, cx);
            }))
            .on_scroll(move |event: &ScrollEvent, _, cx| {
                cx.stop_propagation();
                wheel.update(cx, |player, cx| player.scroll_by(event.delta, cx));
            })
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left((size.width - settled.width) * 0.5)
                    .w(settled.width)
                    .h(settled.height)
                    .child(player.clone()),
            )
            .child(
                h_flex()
                    .absolute()
                    .top_0()
                    .right(px(14.))
                    .h(px(HEADER_H))
                    .gap(px(4.))
                    .child(
                        lb_fullscreen_btn(fullscreen, locale, c)
                            .on_click(cx.listener(|this, _, window, cx| this.toggle_image_viewer_fullscreen(window, cx))),
                    )
                    .child(
                        lb_icon_btn("img-lb-close", "icons/x.svg", locale.text("tab_close"), c)
                            .on_click(cx.listener(|this, _, window, cx| this.close_image_viewer(window, cx))),
                    ),
            )
            .into_any_element()
    }

    fn on_player_viewer_key(
        &mut self,
        player: &Entity<DiagramPlayer>,
        event: &KeyDownEvent,
        fullscreen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.platform || modifiers.alt {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" if fullscreen => self.toggle_image_viewer_fullscreen(window, cx),
            "escape" => self.close_image_viewer(window, cx),
            "f" | "f11" => self.toggle_image_viewer_fullscreen(window, cx),
            key => {
                let key = key.to_string();
                if !player.update(cx, |player, cx| player.on_key(&key, cx)) {
                    return;
                }
            }
        }
        cx.stop_propagation();
    }
}
