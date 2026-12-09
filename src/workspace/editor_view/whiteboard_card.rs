//! Markdown 编辑区白板阅读态卡片：
//! - 复用 `media_cards::diagram_card_shell`，与 Mermaid 卡片在浅色/深色/毛玻璃主题下视觉完全统一；
//! - 零常驻交互状态：不实例化 `Editor` 或 `Renderer`，通过 `whiteboard_engine` 后台光栅化预览；
//! - 按 `(block_id, doc.revision, dark, font_epoch)` 缓存 `src_key`、沿用上一张成图防高度抖动、按实测宽度清晰光栅化；
//! - 标题栏右侧统一纯图标 + tooltip（复制图片、复制源码、上传图床、编辑白板），双击主体进入编辑会话。

use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Icon, WindowExt, h_flex};
use gpui_kit::{
    AnyElement, ClipboardItem, Context, ImageSource, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, StatefulInteractiveElement, Styled, div, img, prelude::*, px,
};

use crate::markdown::lang;
use crate::markdown::richtext::RichBlock;
use crate::media::whiteboard_engine::{self, WhiteboardStatus};
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::editor_view::media_cards::{diagram_card_shell, diagram_icon_btn};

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
        let avail_w = self
            .whiteboard_avail_w
            .borrow()
            .get(&block_id)
            .copied()
            .unwrap_or(est_avail_w);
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
        let mut status =
            whiteboard_engine::render_whiteboard_with_key(src_key, code, dark, scale, avail_w, cx);
        let is_rendering = matches!(status, WhiteboardStatus::Rendering);
        let last_good = self.last_whiteboard_preview.borrow().get(&block_id).cloned();
        match (&status, &last_good) {
            (WhiteboardStatus::Ready(diagram), _) => {
                self.last_whiteboard_preview
                    .borrow_mut()
                    .insert(block_id, diagram.clone());
            }
            (WhiteboardStatus::Rendering, Some(prev)) => {
                status = WhiteboardStatus::Ready(prev.clone());
            }
            (WhiteboardStatus::Empty, _) => {
                self.last_whiteboard_preview.borrow_mut().remove(&block_id);
            }
            _ => {}
        }
        let has_content = matches!(status, WhiteboardStatus::Ready(_));
        let show_picgo = self.is_picgo_upload_enabled() && has_content;

        let diagram_el: AnyElement = match status {
            WhiteboardStatus::Ready(diagram) => {
                let max_w = avail_w.max(1.0);
                let (disp_w, disp_h) = if diagram.width > max_w {
                    (max_w, (diagram.height * max_w / diagram.width.max(1.0)).max(1.0))
                } else {
                    (diagram.width, diagram.height)
                };
                div()
                    .w_full()
                    .py(px(12.))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w(px(disp_w))
                            .h(px(disp_h))
                            .rounded(px(6.))
                            .overflow_hidden()
                            .child(
                                img(ImageSource::Render(diagram.cached.render_image.clone()))
                                    .size_full(),
                            ),
                    )
                    .into_any_element()
            }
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

        let brand_icon: AnyElement = match lang::lookup("excalidraw") {
            Some(spec) => crate::workspace::overlays::slash_menu::render_lang_icon(spec, 15.0),
            None => Icon::default()
                .path("icons/pen-tool.svg")
                .size(px(14.))
                .text_color(pal.accent)
                .into_any_element(),
        };

        let copy_img_btn = diagram_icon_btn(
            ("wb-card-copy-img", block_id),
            "icons/image.svg",
            has_content,
            locale.text("wb_copy_image"),
            pal,
        )
        .when(has_content, |btn| {
            btn.on_click(cx.listener(move |this, _, window, cx| {
                this.copy_whiteboard_block_image(block_id, window, cx);
            }))
        });

        let copy_src_btn = diagram_icon_btn(
            ("wb-card-copy-src", block_id),
            "icons/copy.svg",
            true,
            locale.text("copy"),
            pal,
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            if let Some(raw) = this.doc.blocks.iter().find_map(|b| match b {
                RichBlock::CodeBlock { id, code, .. } if *id == block_id => Some(code.clone()),
                _ => None,
            }) {
                cx.write_to_clipboard(ClipboardItem::new_string(raw));
                window.push_notification(
                    Notification::success(Self::locale(cx).text("copied_notice")),
                    cx,
                );
            }
        }));

        let edit_btn = diagram_icon_btn(
            ("wb-card-edit", block_id),
            "icons/pen-tool.svg",
            true,
            locale.text("wb_edit"),
            pal,
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_whiteboard_block_editor(block_id, window, cx);
        }));

        let actions_row = h_flex()
            .items_center()
            .gap(px(2.))
            .child(copy_img_btn)
            .child(copy_src_btn)
            .when(show_picgo, |row| {
                row.child(
                    diagram_icon_btn(
                        ("wb-card-picgo", block_id),
                        "icons/cloud-upload.svg",
                        true,
                        locale.text("wb_upload_picgo"),
                        pal,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.upload_whiteboard_block_to_picgo(block_id, window, cx);
                    })),
                )
            })
            .child(
                div()
                    .w(px(1.))
                    .h(px(13.))
                    .mx(px(4.))
                    .bg(pal.subtle_border),
            )
            .child(edit_btn)
            .into_any_element();

        let body = div()
            .id(("wb-card-body", block_id))
            .w_full()
            .px(px(14.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 {
                        this.open_whiteboard_block_editor(block_id, window, cx);
                    }
                }),
            )
            .child({
                let avail_sink = self.whiteboard_avail_w.clone();
                let view = cx.entity().downgrade();
                div()
                    .w_full()
                    .on_children_prepainted(move |bounds, _window, cx| {
                        let Some(b) = bounds.first() else { return };
                        let w = f32::from(b.size.width);
                        if w < 1.0 {
                            return;
                        }
                        let changed = avail_sink
                            .borrow_mut()
                            .insert(block_id, w)
                            .is_none_or(|old| (old - w).abs() > 0.5);
                        if changed && (w - avail_w).abs() > 0.5 {
                            let view = view.clone();
                            cx.defer(move |cx| {
                                let _ = view.update(cx, |_, cx| cx.notify());
                            });
                        }
                    })
                    .child(div().w_full().child(diagram_el))
            })
            .into_any_element();

        diagram_card_shell(
            ("wb-card", block_id),
            pal,
            false,
            brand_icon,
            locale.text("wb_title"),
            is_rendering.then(|| locale.text("wb_rendering")),
            actions_row,
            None,
            body,
        )
    }
}
