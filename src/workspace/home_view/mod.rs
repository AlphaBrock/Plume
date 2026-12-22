//! 主页（左侧导航栏、右侧画布内容区）：“最近”用来接着写，“文件库”按文件夹浏览，页头固定搜索。

mod doc_views;
pub(in crate::workspace) mod layout;
pub(in crate::workspace) mod morph;
mod nav_rail;
mod settings_view;

use gpui_kit::{
    AnyElement, Context, ExternalPaths, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    ScrollHandle, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_kit::component::{ElementExt, h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement;

use crate::markdown::richtext::RichBlock;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;

impl MarkdownWorkspace {
    /// 主页文档总览（三层视觉层次：左侧 MicaAlt 玻璃导航栏 → 右侧中性浅灰画布 → 纯白带投影卡片）。
    pub(super) fn render_home_page(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = Self::locale(cx);
        let has_active_doc = self.doc.file_path.is_some()
            || self.doc.dirty
            || self.doc.blocks.len() > 1
            || self
                .doc
                .blocks
                .first()
                .and_then(RichBlock::rich_text)
                .is_some_and(|rt| !rt.is_empty());

        let left_rail = self.render_home_nav_rail(pal, locale, has_active_doc, window, cx);
        let mut header = None;
        let (content_inner, active_scroll, scroll_id, anim_key, anim_dir): (
            gpui_kit::Div,
            &ScrollHandle,
            &'static str,
            (&'static str, u64),
            motion::ViewDirection,
        ) = if self.home.settings_open {
            let card_shadow = theme::card_shadow(cx);
            (
                self.render_settings_content(pal, locale, &card_shadow, window, cx),
                &self.home.settings_scroll,
                "home-settings-scroll",
                ("home-settings-anim", self.home.settings_anim_epoch),
                self.home.settings_nav_dir,
            )
        } else {
            if self.home.tick_view_morph() {
                window.request_animation_frame();
            }
            let query = self.home_query(cx);
            let items = self.home_items(window, cx);
            header = Some(self.render_home_header(pal, locale, &items, cx));
            (
                self.render_home_doc_area(pal, locale, &query, &items, window, cx),
                &self.home.scroll,
                "home-page-scroll",
                ("home-tab-anim", self.home.tab_anim_epoch),
                self.home.tab_nav_dir,
            )
        };
        // 哪些行看得见是按上一帧的视口大小算的：大小变了就再画一帧
        let drawn_for = (!self.home.settings_open).then(|| self.home_viewport(window));

        let right_panel = v_flex()
            .id("home-drop-zone")
            .relative()
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .rounded(px(theme::PANEL_RADIUS))
            .bg(pal.home_canvas_bg)
            .border_1()
            .border_color(pal.panel_border)
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_2().border_color(pal.accent)
            })
            // 搜索框里的方向键、回车先归主页：在结果里移动和打开
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if this.handle_home_key(ev, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .children(header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .on_prepaint(move |bounds, window, _| {
                        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                        if drawn_for.is_some_and(|d| (d.0 - w).abs() > 0.5 || (d.1 - h).abs() > 0.5) {
                            window.request_animation_frame();
                        }
                    })
                    .child(
                        div()
                            .id(scroll_id)
                            .track_scroll(active_scroll)
                            .size_full()
                            .overflow_y_scroll()
                            .child(motion::animate_view_dir(content_inner, anim_key, anim_dir)),
                    )
                    .vertical_scrollbar(active_scroll),
            );

        h_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .gap(px(theme::GAP))
            .child(left_rail)
            .child(right_panel)
            .into_any_element()
    }
}
