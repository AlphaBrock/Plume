//! Markdown 编辑区白板阅读态卡片：
//! - 零常驻交互状态：不实例化 `Editor` 或 `Renderer`，仅通过 `whiteboard_engine` 后台光栅化预览；
//! - 双击或点「编辑白板」展开沉浸式全区会话编辑器；
//! - 支持一键复制高清图片、开启 PicGo 时一键上传转为 `.excalidraw.svg` 跨设备链接。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, ImageSource, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, StatefulInteractiveElement, Styled, div, img, prelude::*, px,
};

use crate::media::whiteboard_engine::{self, WhiteboardStatus};
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;

impl MarkdownWorkspace {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_whiteboard_card(
        &self,
        block_id: u64,
        code: &str,
        pal: Palette,
        dark: bool,
        locale: Locale,
        scale: f32,
        est_avail_w: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let font_epoch = crate::whiteboard::platform::hand_font_epoch();
        let doc_rev = self.doc.revision;
        let src_key = {
            let mut map = self.whiteboard_src_keys.borrow_mut();
            if let Some(&(rev, cached_dark, cached_epoch, key)) = map.get(&block_id)
                && rev == doc_rev
                && cached_dark == dark
                && cached_epoch == font_epoch
            {
                key
            } else {
                let key = whiteboard_engine::compute_source_key(code, dark, font_epoch);
                map.insert(block_id, (doc_rev, dark, font_epoch, key));
                key
            }
        };
        let status =
            whiteboard_engine::render_whiteboard_with_key(src_key, code, dark, scale, est_avail_w, cx);
        let has_content = matches!(status, WhiteboardStatus::Ready(_));
        let show_picgo = self.is_picgo_upload_enabled() && has_content;

        let body: AnyElement = match status {
            WhiteboardStatus::Ready(diagram) => div()
                .w_full()
                .py(px(12.))
                .px(px(10.))
                .flex()
                .justify_center()
                .child(
                    div()
                        .w(px(diagram.width.min(est_avail_w.max(160.))))
                        .h(px(
                            if diagram.width > est_avail_w && est_avail_w > 160. {
                                diagram.height * est_avail_w / diagram.width
                            } else {
                                diagram.height
                            },
                        ))
                        .rounded(px(6.))
                        .overflow_hidden()
                        .child(img(ImageSource::Render(diagram.cached.render_image.clone())).size_full()),
                )
                .into_any_element(),
            WhiteboardStatus::Empty => div()
                .w_full()
                .py(px(32.))
                .px(px(16.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(
                    Icon::default()
                        .path("icons/pen-tool.svg")
                        .size(px(24.))
                        .text_color(pal.text_dimmed),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(pal.text_muted)
                        .child(locale.text("wb_empty_card")),
                )
                .into_any_element(),
            WhiteboardStatus::Rendering => div()
                .w_full()
                .py(px(24.))
                .flex()
                .justify_center()
                .text_size(px(12.5))
                .text_color(pal.text_muted)
                .child(locale.text("wb_rendering"))
                .into_any_element(),
            WhiteboardStatus::Error(err) => div()
                .w_full()
                .py(px(16.))
                .px(px(14.))
                .text_size(px(12.5))
                .text_color(cx.theme().danger)
                .child(locale.format("wb_card_error", "reason", &err.display(locale)))
                .into_any_element(),
        };

        let header = h_flex()
            .w_full()
            .px(px(10.))
            .py(px(6.))
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(pal.subtle_border)
            .bg(pal.muted_surface.opacity(0.6))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .text_color(pal.text_muted)
                    .child(Icon::default().path("icons/pen-tool.svg").size(px(13.5)).text_color(pal.accent))
                    .child(locale.text("wb_title")),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(4.))
                    .when(has_content, |row| {
                        let copy_tip = locale.text("wb_copy_image");
                        row.child(
                            div()
                                .id(("wb-card-copy", block_id))
                                .size(px(26.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_color(pal.text_muted)
                                .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                                .tooltip(move |w, cx| Tooltip::new(copy_tip).build(w, cx))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.copy_whiteboard_block_image(block_id, window, cx);
                                }))
                                .child(Icon::default().path("icons/clipboard-copy.svg").size(px(14.))),
                        )
                    })
                    .when(show_picgo, |row| {
                        let tip = locale.text("wb_upload_picgo");
                        row.child(
                            div()
                                .id(("wb-card-picgo", block_id))
                                .size(px(26.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_color(pal.text_muted)
                                .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                                .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.upload_whiteboard_block_to_picgo(block_id, window, cx);
                                }))
                                .child(Icon::default().path("icons/cloud-upload.svg").size(px(14.))),
                        )
                    })
                    .child(
                        Button::new(("wb-card-edit", block_id))
                            .ghost()
                            .xsmall()
                            .label(locale.text("wb_edit"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_whiteboard_block_editor(block_id, window, cx);
                            })),
                    ),
            );

        v_flex()
            .id(("wb-card", block_id))
            .w_full()
            .rounded(px(10.))
            .border_1()
            .border_color(pal.border)
            .bg(if dark {
                gpui_kit::rgb(0x16171a).into()
            } else {
                pal.card_surface
            })
            .overflow_hidden()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    if ev.click_count == 2 {
                        cx.stop_propagation();
                        this.open_whiteboard_block_editor(block_id, window, cx);
                    }
                }),
            )
            .child(header)
            .child(body)
            .into_any_element()
    }
}
