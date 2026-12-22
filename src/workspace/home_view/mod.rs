//! 主页文档总览（三层视觉层次：左侧 MicaAlt 玻璃导航栏、右侧画布内容区与右上角浮动搜索条）。

mod doc_views;
mod nav_rail;
mod settings_view;

use gpui_kit::{
    AnyElement, Context, ExternalPaths, InteractiveElement, IntoElement, MouseButton, ParentElement,
    ScrollHandle, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::*;

use crate::markdown::richtext::RichBlock;
use crate::storage::home::{HomeDocItem, HomeFolderItem, HomeSort};
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{HomeTab, OverlayKind, lucide_icon};

impl MarkdownWorkspace {
    /// 主页文档总览（三层视觉层次：左侧 MicaAlt 玻璃导航栏 → 右侧中性浅灰画布 → 纯白带投影卡片）。
    pub(super) fn render_home_page(
        &self,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = Self::locale(cx);
        let is_zh = locale == Locale::Chinese;
        let query = self.home_search_input.read(cx).value().trim().to_lowercase();
        let card_shadow = theme::card_shadow(cx);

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
        let (content_inner, active_scroll, scroll_id, anim_key, anim_dir): (
            gpui_kit::Div,
            &ScrollHandle,
            &'static str,
            (&'static str, u64),
            motion::ViewDirection,
        ) = if self.home.settings_open {
            (
                self.render_settings_content(pal, locale, &card_shadow, window, cx),
                &self.home.settings_scroll,
                "home-settings-scroll",
                ("home-settings-anim", self.home.settings_anim_epoch),
                self.home.settings_nav_dir,
            )
        } else {
            let base_docs: &[HomeDocItem] = match self.home.tab {
                HomeTab::AllDocs => &self.home.snapshot.docs,
                HomeTab::Recent => &self.home.snapshot.recent_docs,
            };
            let mut docs: Vec<HomeDocItem> = base_docs
                .iter()
                .filter(|d| {
                    query.is_empty()
                        || d.title.to_lowercase().contains(&query)
                        || d.file_name.to_lowercase().contains(&query)
                        || d.preview_lines
                            .iter()
                            .any(|line| line.to_lowercase().contains(&query))
                        || d.parent_label.to_lowercase().contains(&query)
                })
                .cloned()
                .collect();
            // “最近打开”保持打开顺序，排序设置只管文件夹里的文档
            match self.prefs.home_sort {
                _ if self.home.tab == HomeTab::Recent => {}
                HomeSort::Modified => docs.sort_by(|a, b| {
                    let ord = a.modified_secs.cmp(&b.modified_secs);
                    if self.prefs.home_sort_desc {
                        ord.reverse()
                    } else {
                        ord
                    }
                }),
                HomeSort::Name => docs.sort_by(|a, b| {
                    let ord = a
                        .title
                        .chars()
                        .flat_map(char::to_lowercase)
                        .cmp(b.title.chars().flat_map(char::to_lowercase));
                    if self.prefs.home_sort_desc {
                        ord.reverse()
                    } else {
                        ord
                    }
                }),
            }

            let folders: Vec<HomeFolderItem> = if self.home.tab == HomeTab::AllDocs {
                self.home.snapshot
                    .folders
                    .iter()
                    .filter(|f| query.is_empty() || f.name.to_lowercase().contains(&query))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };

            (
                self.render_home_doc_area(
                    pal,
                    locale,
                    is_zh,
                    &query,
                    &card_shadow,
                    &folders,
                    docs,
                    window,
                    cx,
                ),
                &self.home.scroll,
                "home-page-scroll",
                ("home-tab-anim", self.home.tab_anim_epoch),
                self.home.tab_nav_dir,
            )
        };

        // 点击顶栏右侧 🔍 或按下 Ctrl+F 时在主页右上角浮出搜索条（设置页不显示），支持 Presence 进退场
        let show_home_search = !self.home.settings_open && (self.home.search_open || !query.is_empty());
        let search_presence =
            motion::overlay_presence("home-search-presence", show_home_search, window, cx);
        let home_search_overlay = search_presence.visible().then(|| {
            let bar = search_presence.apply(
                theme::floating_panel(cx)
                    .w(px(292.))
                    .h(px(38.))
                    .px(px(10.))
                    .rounded(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(search_presence.open, |d| {
                        d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                                this.dismiss_on_outside(OverlayKind::HomeSearch, window, cx)
                            }))
                    })
                    .child(
                        Icon::default()
                            .path("icons/search.svg")
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(pal.text_dimmed),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.home_search_input)
                                .small()
                                .appearance(false)
                                .bordered(false)
                                .cleanable(true),
                        ),
                    )
                    .child(
                        Button::new("btn-home-search-close")
                            .ghost()
                            .xsmall()
                            .compact()
                            .icon(lucide_icon("icons/x.svg"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_home_search(window, cx);
                            })),
                    ),
                motion::PopoverDirection::Down(8.0),
            );
            div().absolute().top(px(14.)).right(px(24.)).child(bar)
        });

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
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id(scroll_id)
                            .track_scroll(active_scroll)
                            .size_full()
                            .overflow_y_scroll()
                            .child(motion::animate_view_dir(content_inner, anim_key, anim_dir)),
                    )
                    .vertical_scrollbar(active_scroll),
            )
            .when_some(home_search_overlay, |d, ov| d.child(ov));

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
