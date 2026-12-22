//! 媒体与富块卡片渲染：Mermaid 图表卡片、行内视频卡片、`[TOC]` 目录块与公式块。

use std::path::{Path, PathBuf};

use gpui_kit::{
    Anchor, AnyElement, App, Bounds, ClipboardItem, ContentMask, Context, FontStyle, FontWeight, Hsla, ImageSource,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels,
    StatefulInteractiveElement, Styled, TextAlign, TextRun, Window, canvas, div, img, point, px, rgb,
    rgba, transparent_black,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{
    ActiveTheme, ElementExt, Icon, Sizable, WindowExt, h_flex, v_flex,
};
use gpui_kit::component::input::Editor;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;

use crate::markdown::lang;
use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::media::{image_cache, video_player};
use crate::media::mermaid_engine::{self, DiagramLabel, LabelAnchor, MathStatus, MermaidStatus};
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::chrome::menu::menu_key;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::lucide_icon;

/// 供 Mermaid、白板与视频/音频卡片共用的统一卡片骨架（12px 圆角、底色、边框、36px 标题栏、悬停边框与单击拦截）。
#[allow(clippy::too_many_arguments)]
pub(super) fn diagram_card_shell(
    id: (&'static str, u64),
    pal: Palette,
    accent_border: bool,
    brand_icon: AnyElement,
    title: impl Into<gpui_kit::SharedString>,
    rendering_hint: Option<gpui_kit::SharedString>,
    actions_row: AnyElement,
    extra_top: Option<AnyElement>,
    body: AnyElement,
) -> AnyElement {
    let title: gpui_kit::SharedString = title.into();
    v_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .rounded(px(crate::workspace::editor_view::block_controls::CODE_RADIUS))
        .bg(pal.code_bg)
        .border_1()
        .border_color(if accent_border {
            pal.accent.opacity(0.70)
        } else {
            pal.code_border
        })
        .when(!accent_border, |d| {
            d.hover(move |s| s.border_color(pal.text_dimmed.opacity(0.35)))
        })
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .w_full()
                .h(px(36.))
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(12.))
                .bg(pal.code_header_bg)
                .border_b_1()
                .border_color(pal.subtle_border)
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(7.))
                        .child(brand_icon)
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pal.text_muted)
                                .child(title),
                        )
                        .when_some(rendering_hint, |d, hint| {
                            d.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .text_color(pal.text_dimmed)
                                    .child("·"),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .text_color(pal.text_dimmed)
                                    .child(hint),
                            )
                        }),
                )
                .child(div().flex_shrink_0().child(actions_row)),
        )
        .children(extra_top)
        .child(body)
        .into_any_element()
}

/// 卡片标题栏右侧纯图标操作按钮（26×26 圆角按钮 + tooltip）。
pub(super) fn diagram_icon_btn(
    id: (&'static str, u64),
    icon: &'static str,
    enabled: bool,
    tip: &'static str,
    pal: Palette,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded(px(6.))
        .text_color(if enabled {
            pal.text_muted
        } else {
            pal.text_dimmed.opacity(0.45)
        })
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                })
        })
        .child(Icon::default().path(icon).size(px(14.)))
}

impl MarkdownWorkspace {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_mermaid_card(
        &self,
        block_id: u64,
        code: &str,
        pal: Palette,
        dark: bool,
        locale: Locale,
        scale: f32,
        est_avail_w: f32,
        // 显示放大倍数（放映时 > 1）：按 `可用宽 / grow` 排版、按 `scale * grow` 光栅化，再放大 grow 倍显示，字和线都清楚
        grow: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_editing = self.editing_mermaid_id == Some(block_id);
        let avail_w = self
            .mermaid_avail_w
            .borrow()
            .get(&block_id)
            .copied()
            .unwrap_or(est_avail_w);
        let code_for_copy = code.to_string();
        let code_for_img_copy = code.to_string();
        let code_for_zoom = code.to_string();
        let grow = grow.max(1.0);
        let layout_w = avail_w / grow;
        let mut mermaid_status = mermaid_engine::render_mermaid(code, dark, scale * grow, layout_w, cx);
        let is_rendering = matches!(mermaid_status, MermaidStatus::Rendering);
        let last_good = self.last_mermaid_preview.borrow().get(&block_id).cloned();
        match (&mermaid_status, &last_good) {
            (MermaidStatus::Ready(diagram), _) => {
                self.last_mermaid_preview
                    .borrow_mut()
                    .insert(block_id, diagram.clone());
            }
            // 新图仍在后台光栅化时沿用上一张成图，避免编辑源码时高度塌陷闪烁
            (MermaidStatus::Rendering, Some(prev)) => {
                mermaid_status = MermaidStatus::Ready(prev.clone());
            }
            _ => {}
        }
        let has_diagram = matches!(mermaid_status, MermaidStatus::Ready(_));
        let diagram_el: AnyElement = match mermaid_status {
            MermaidStatus::Ready(diagram) => {
                let (dw, dh) = (diagram.width, diagram.height);
                let target = mermaid_engine::diagram_width(diagram.natural_width, layout_w);
                // 这张就是当前宽度画的：按它自己的尺寸显示，一个纹理像素对一个屏幕像素。
                // 卡片宽度变了、新图还在画时，先把这张按目标尺寸等比缩放顶上
                let current = (dw - target).abs() <= 1.0 / scale.max(1.0) + 0.01;
                let (w, h) = if current { (dw, dh) } else { (target, dh * target / dw.max(1.0)) };
                let (w, h) = (w * grow, h * grow);

                let labels = diagram.labels.clone();
                let mut frame = div()
                    .relative()
                    .flex_none()
                    .w(px(w))
                    .h(px(h))
                    .child(img(ImageSource::Render(diagram.cached.render_image.clone())).size_full());
                if !labels.is_empty() {
                    frame = frame.child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, cx| paint_diagram_labels(bounds, dw, dh, &labels, window, cx),
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    );
                }
                h_flex().w_full().py(px(12.)).justify_center().overflow_hidden().child(frame).into_any_element()
            }
            MermaidStatus::Rendering => div()
                .w_full()
                .py(px(18.))
                .flex()
                .justify_center()
                .text_size(px(12.5))
                .text_color(pal.text_muted)
                .child(locale.text("mermaid_rendering"))
                .into_any_element(),
            MermaidStatus::Error(err) => div()
                .w_full()
                .py(px(12.))
                .text_size(px(12.5))
                .text_color(cx.theme().danger)
                .child(format!("Mermaid: {err}"))
                .into_any_element(),
        };

        let tpl_key = menu_key("mmd-tpl", block_id);
        let tpl_open = self.app_menu_key() == Some(tpl_key);
        let tpl_tip = locale.text("mermaid_template");
        let template_btn = h_flex()
            .id(("mmd-tpl", block_id))
            .h(px(26.))
            .px(px(6.))
            .gap(px(2.))
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .cursor_pointer()
            .text_color(if tpl_open { pal.accent } else { pal.text_muted })
            .when(tpl_open, |d| d.bg(pal.active_bg))
            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(tpl_tip).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                let entries = this.mermaid_template_menu(block_id, cx);
                this.toggle_trigger_menu(tpl_key, Anchor::TopRight, entries, cx);
            }))
            .child(Icon::default().path("icons/sparkles.svg").size(px(13.5)))
            .child(Icon::default().path("icons/chevron-down.svg").size(px(11.)));
        let template_btn = self.menu_trigger(tpl_key, template_btn);

        // 放大查看：和图片、白板一样在查看器里打开（可缩放、平移、全屏），按原尺寸 2 倍现画一张高清图
        let zoom_btn = diagram_icon_btn(
            ("mmd-zoom", block_id),
            "icons/maximize-2.svg",
            has_diagram,
            locale.text("image_zoom"),
            pal,
        )
        .when(has_diagram, |btn| {
            btn.on_click(cx.listener(move |this, _, window, cx| {
                this.open_mermaid_in_viewer(code_for_zoom.clone(), dark, window, cx);
            }))
        });

        let copy_img_enabled = has_diagram;
        let copy_img_tip = locale.text("copy_image");
        let copy_img_btn = div()
            .id(("mmd-copy-img", block_id))
            .flex()
            .items_center()
            .justify_center()
            .size(px(26.))
            .rounded(px(6.))
            .text_color(if copy_img_enabled {
                pal.text_muted
            } else {
                pal.text_dimmed.opacity(0.45)
            })
            .when(copy_img_enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(copy_img_tip).build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // 屏上那张按屏幕倍率光栅化，复制时另画一张 2× 高清图
                        if let Some(cached) =
                            mermaid_engine::get_cached_mermaid_image(&code_for_img_copy, dark)
                        {
                            this.copy_cached_image_to_clipboard(cached, window, cx);
                        }
                    }))
            })
            .child(Icon::default().path("icons/image.svg").size(px(14.)));

        let copy_src_tip = locale.text("copy");
        let copied_msg = locale.text("copied_notice").to_string();
        let copy_src_btn = div()
            .id(("mmd-copy-src", block_id))
            .flex()
            .items_center()
            .justify_center()
            .size(px(26.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_color(pal.text_muted)
            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(copy_src_tip).build(window, cx)
            })
            .on_click(cx.listener(move |_this, _, window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(code_for_copy.clone()));
                window.push_notification(Notification::success(copied_msg.clone()), cx);
            }))
            .child(Icon::default().path("icons/copy.svg").size(px(14.)));

        let edit_tip = if is_editing {
            locale.text("done_edit")
        } else {
            locale.text("edit_mermaid")
        };
        // 只放图标，文字放进悬停提示，标题栏右侧更紧凑
        let edit_btn = div()
            .id(("mmd-toggle", block_id))
            .flex()
            .items_center()
            .justify_center()
            .size(px(26.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(is_editing, |d| {
                d.bg(pal.accent.opacity(0.13))
                    .text_color(pal.accent)
                    .border_1()
                    .border_color(pal.accent.opacity(0.35))
            })
            .when(!is_editing, |d| {
                d.text_color(pal.text_muted)
                    .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            })
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(edit_tip).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.toggle_mermaid_edit(block_id, window, cx);
            }))
            .child(
                Icon::default()
                    .path(if is_editing { "icons/check.svg" } else { "icons/code.svg" })
                    .size(px(14.)),
            );

        let brand_icon: AnyElement = match lang::lookup("mermaid") {
            Some(spec) => crate::workspace::overlays::slash_menu::render_lang_icon(spec, 15.0),
            None => Icon::default()
                .path("icons/git-branch.svg")
                .size(px(14.))
                .text_color(Hsla::from(rgb(0xa855f7)))
                .into_any_element(),
        };

        let actions_row = h_flex()
            .items_center()
            .gap(px(2.))
            .child(zoom_btn)
            .child(template_btn)
            .child(copy_img_btn)
            .child(copy_src_btn)
            .child(
                div()
                    .w(px(1.))
                    .h(px(13.))
                    .mx(px(4.))
                    .bg(pal.subtle_border),
            )
            .child(edit_btn)
            .into_any_element();

        // 编辑源码时：源码编辑区置顶紧贴标题栏，下方同步实时渲染图表（与 HTML / 公式块编辑体验一致）
        let extra_top = is_editing.then(|| {
            // 代码编辑器不会自增高：按当前行数给出高度，和代码块一样完整显示全部源码、不出现内部滚动；
            // 按换行数 + 1 计行，末尾回车后的空行也有位置放光标
            const LINE_H: f32 = 22.;
            const FRAME_PAD: f32 = 18.;
            let rows = self.mermaid_input.read(cx).value().matches('\n').count() + 1;
            motion::animate_popover_dir(
                div()
                    .w_full()
                    .p(px(10.))
                    .border_b_1()
                    .border_color(pal.subtle_border)
                    // 输入框有自己的右键菜单，不再冒泡到编辑区弹第二个
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .child(
                        Editor::new(&self.mermaid_input)
                            .h(px(rows as f32 * LINE_H + FRAME_PAD))
                            .font(theme::mono_font())
                            .text_size(px(14.))
                            .line_height(px(LINE_H)),
                    ),
                ("mmd-edit-anim", block_id),
                motion::PopoverDirection::Down(8.0),
            )
            .into_any_element()
        });

        let body = div()
            .id(("mmd-body", block_id))
            .w_full()
            .px(px(14.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 && this.editing_mermaid_id != Some(block_id) {
                        this.toggle_mermaid_edit(block_id, window, cx);
                    }
                }),
            )
            .child({
                // 量出图表实际可用的宽度：和估算差了就记下并重画，按真实宽度光栅化
                let avail_sink = self.mermaid_avail_w.clone();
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
            ("mmd-card", block_id),
            pal,
            is_editing,
            brand_icon,
            "Mermaid",
            is_rendering.then(|| locale.text("mermaid_rendering").into()),
            // 放映时不要卡片上的操作按钮
            if self.presenting() { div().into_any_element() } else { actions_row },
            extra_top,
            body,
        )
    }

    /// 打开或收起 Mermaid 卡片的源码编辑区
    pub(in crate::workspace) fn toggle_mermaid_edit(&mut self, block_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.doc.blocks.iter().enumerate().find_map(|(i, b)| match b {
            RichBlock::CodeBlock { id, code, .. } if *id == block_id => Some((i, code.clone())),
            _ => None,
        });
        let Some((idx, code)) = found else {
            return;
        };
        if self.editing_mermaid_id == Some(block_id) {
            self.editing_mermaid_id = None;
            self.trigger_flow_collapse(idx + 1, Some(48.0), cx);
            window.focus(&self.focus_handle, cx);
        } else {
            self.editing_mermaid_id = Some(block_id);
            self.trigger_flow_expand(idx + 1, Some(48.0), cx);
            self.with_sync_suppressed(|this| {
                this.mermaid_input.update(cx, |s, cx| {
                    s.set_value(code, window, cx);
                    s.focus(window, cx);
                });
            });
        }
        cx.notify();
    }

    /// 打开或收起视频卡片的源码编辑区
    pub(in crate::workspace) fn toggle_video_edit(&mut self, block_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_video_id == Some(block_id) {
            self.editing_video_id = None;
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }
        let raw_html = self.doc.blocks.iter().find(|b| b.id() == block_id).and_then(|b| match b {
            RichBlock::HtmlBlock { html, .. } => Some(html.clone()),
            RichBlock::Paragraph { content, .. } => Some(content.src().to_string()),
            _ => None,
        });
        let Some(raw_html) = raw_html else {
            return;
        };
        self.editing_video_id = Some(block_id);
        self.with_sync_suppressed(|this| {
            this.video_source_input.update(cx, |s, cx| {
                s.set_value(raw_html, window, cx);
                s.focus(window, cx);
            });
        });
        cx.notify();
    }

    /// 视频卡片的播放按钮：正在播就停，没在播就播
    pub(in crate::workspace) fn toggle_inline_video(&mut self, block_id: u64, src: String, cx: &mut Context<Self>) {
        if self.playing_video_id == Some(block_id) {
            self.stop_inline_video();
            cx.notify();
        } else {
            self.play_inline_video(block_id, src, cx);
        }
    }

    /// 交给系统播放器或浏览器打开的地址：网络视频原样，本地文件转成 `file:///`
    pub(in crate::workspace) fn video_open_target(src: &str, base_dir: Option<&Path>) -> String {
        if image_cache::is_remote_uri(src) {
            return src.to_string();
        }
        video_player::resolve_local_video_path(src, base_dir).map_or_else(
            || src.to_string(),
            |p| format!("file:///{}", p.to_string_lossy().replace('\\', "/")),
        )
    }

    /// 在图片查看器里放大看 Mermaid 图：后台出图，放大时重画看得见的那一块
    pub(in crate::workspace) fn open_mermaid_in_viewer(&mut self, code: String, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_rendered_lightbox(
            "Mermaid".to_string(),
            move || mermaid_engine::mermaid_for_viewer(&code, dark),
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_video_card(
        &self,
        block: &RichBlock,
        block_id: u64,
        video_src: String,
        base_dir_for_video: &Option<PathBuf>,
        est_w: f32,
        pal: Palette,
        dark: bool,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let raw_html = match block {
            RichBlock::HtmlBlock { html, .. } => html.clone(),
            RichBlock::Paragraph { content, .. } => content.src().to_string(),
            _ => String::new(),
        };
        let is_playing = self.playing_video_id == Some(block_id);
        let is_player_ready = is_playing
            && video_player::is_inline_video_ready(&video_src, base_dir_for_video.as_deref());
        let is_loading_player = is_playing && !is_player_ready;
        let show_loading_hint = is_loading_player
            && self
                .playing_video_started
                .is_some_and(|t| t.elapsed() >= std::time::Duration::from_millis(65));
        let reduce_motion = cx.reduce_motion();
        let is_editing_vid = self.editing_video_id == Some(block_id);
        let meta = video_player::get_video_meta(&video_src, base_dir_for_video.as_deref());
        let is_audio = video_player::is_audio_only(&video_src, meta.as_deref());
        let poster_img = (!is_audio)
            .then(|| meta.as_ref().and_then(|m| m.poster.clone()))
            .flatten();
        let dur_text = meta
            .as_ref()
            .and_then(|m| m.duration_secs)
            .map(video_player::format_duration)
            .filter(|s| !s.is_empty());
        let res_text = (!is_audio)
            .then(|| {
                meta.as_ref().and_then(|m| match (m.width, m.height) {
                    (Some(w), Some(h)) if w > 0 && h > 0 => Some(format!("{w}×{h}")),
                    _ => None,
                })
            })
            .flatten();
        let viewport_h = if is_audio {
            68.0
        } else {
            meta.as_ref()
                .and_then(|m| match (m.width, m.height) {
                    (Some(w), Some(h)) if w > 0 && h > 0 => {
                        let ratio = (h as f32) / (w as f32);
                        Some((680.0 * ratio).clamp(240.0, 420.0).round())
                    }
                    _ => None,
                })
                .unwrap_or(340.0)
        };

        let display_name = image_cache::percent_decode_utf8(&video_src)
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("video")
            .to_string();
        let open_target = Self::video_open_target(&video_src, base_dir_for_video.as_deref());

        let src_for_play = video_src.clone();
        let src_for_btn = video_src.clone();
        let raw_for_copy = raw_html.clone();
        let raw_for_drawer = raw_html.clone();
        let vbounds_slot = self.video_viewport_bounds.clone();

        let mut meta_badge = String::new();
        if let Some(d) = &dur_text {
            meta_badge.push_str(d);
        }
        if let Some(r) = &res_text {
            if !meta_badge.is_empty() {
                meta_badge.push_str(" · ");
            }
            meta_badge.push_str(r);
        }

        let brand_icon: AnyElement = Icon::default()
            .path(if is_audio { "icons/volume-2.svg" } else { "icons/video.svg" })
            .size(px(14.5))
            .flex_shrink_0()
            .text_color(Hsla::from(rgb(0x0ea5e9)))
            .into_any_element();

        let play_tip = if is_playing {
            locale.text("video_stop")
        } else {
            locale.text("video_play")
        };
        let play_btn = div()
            .id(("vid-play-btn", block_id))
            .flex()
            .items_center()
            .justify_center()
            .size(px(26.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(is_playing, |d| {
                d.bg(pal.accent.opacity(0.13))
                    .text_color(pal.accent)
                    .border_1()
                    .border_color(pal.accent.opacity(0.35))
            })
            .when(!is_playing, |d| {
                d.text_color(pal.text_muted)
                    .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            })
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(play_tip).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_inline_video(block_id, src_for_btn.clone(), cx);
            }))
            .child(
                Icon::default()
                    .path(if is_playing { "icons/pause.svg" } else { "icons/play.svg" })
                    .size(px(14.)),
            );

        let open_ext_btn = diagram_icon_btn(
            ("vid-open-ext", block_id),
            "icons/external-link.svg",
            true,
            locale.text("video_open_external"),
            pal,
        )
        .on_click(move |_, _, cx| {
            cx.open_url(&open_target);
        });

        let copied_msg = locale.text("copied_notice").to_string();
        let copy_src_btn = diagram_icon_btn(
            ("vid-copy-src", block_id),
            "icons/copy.svg",
            true,
            locale.text("copy"),
            pal,
        )
        .on_click(cx.listener(move |_this, _, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(raw_for_copy.clone()));
            window.push_notification(Notification::success(copied_msg.clone()), cx);
        }));

        let edit_tip = if is_editing_vid {
            locale.text("done_edit")
        } else {
            locale.text("edit_mermaid")
        };
        let edit_btn = div()
            .id(("vid-edit-src", block_id))
            .flex()
            .items_center()
            .justify_center()
            .size(px(26.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(is_editing_vid, |d| {
                d.bg(pal.accent.opacity(0.13))
                    .text_color(pal.accent)
                    .border_1()
                    .border_color(pal.accent.opacity(0.35))
            })
            .when(!is_editing_vid, |d| {
                d.text_color(pal.text_muted)
                    .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            })
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(edit_tip).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.toggle_video_edit(block_id, window, cx);
            }))
            .child(
                Icon::default()
                    .path(if is_editing_vid { "icons/check.svg" } else { "icons/code.svg" })
                    .size(px(14.)),
            );

        let actions_row = h_flex()
            .items_center()
            .gap(px(2.))
            .child(play_btn)
            .child(open_ext_btn)
            .child(copy_src_btn)
            .child(
                div()
                    .w(px(1.))
                    .h(px(13.))
                    .mx(px(4.))
                    .bg(pal.subtle_border),
            )
            .child(edit_btn)
            .into_any_element();

        // 源码编辑抽屉置顶紧贴标题栏，接入全局双向弹簧展开/收起（reveal_vertical），
        // 打开与关闭均平滑随动（不 1 帧硬收），同时驱动下方视口与 WebView2 同步位移；
        // 收起动画期间使用本块源码只读快照，避免与另一张刚打开编辑器的卡片共用同一 `EditorState` 冲突。
        let extra_top = Some({
            const LINE_H: f32 = 22.;
            const FRAME_PAD: f32 = 18.;
            let card_inner_w = self
                .video_viewport_bounds
                .borrow()
                .get(&block_id)
                .map(|b| f32::from(b.size.width))
                .filter(|&w| w > 80.0)
                .unwrap_or(est_w)
                .max(200.0);
            let avail_text_w = (card_inner_w - 32.0).max(160.0);
            let rows = if is_editing_vid {
                let value = self.video_source_input.read(cx).value();
                estimate_wrapped_editor_rows(value.as_ref(), avail_text_w, 8.8, 2, 8)
            } else {
                estimate_wrapped_editor_rows(&raw_for_drawer, avail_text_w, 8.8, 2, 8)
            };
            let editor_h = px(rows as f32 * LINE_H + FRAME_PAD);
            let drawer_inner: AnyElement = if is_editing_vid {
                Editor::new(&self.video_source_input)
                    .h(editor_h)
                    .overflow_hidden()
                    .font(theme::mono_font())
                    .text_size(px(14.))
                    .line_height(px(LINE_H))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .h(editor_h)
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(cx.theme().radius)
                    .bg(if dark { pal.card_surface } else { pal.paper_bg })
                    .border_1()
                    .border_color(cx.theme().input)
                    .overflow_hidden()
                    .font(theme::mono_font())
                    .text_size(px(14.))
                    .line_height(px(LINE_H))
                    .text_color(pal.text_muted)
                    .child(raw_for_drawer)
                    .into_any_element()
            };
            motion::reveal_vertical(
                ("vid-edit-reveal", block_id),
                is_editing_vid,
                div()
                    .w_full()
                    .p(px(10.))
                    .border_b_1()
                    .border_color(pal.subtle_border)
                    // 输入框有自己的右键菜单，不再冒泡到编辑区弹第二个
                    .when(is_editing_vid, |d| d.on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation()))
                    .child(drawer_inner),
                window,
                cx,
            )
        });

        let stage_bg: Hsla = if is_audio {
            if dark {
                rgb(0x191a1e).into()
            } else {
                pal.paper_bg
            }
        } else if is_player_ready || poster_img.is_some() || dark {
            rgb(0x141518).into()
        } else {
            pal.muted_surface
        };
        let stage_border: Hsla = if !is_audio && (is_player_ready || poster_img.is_some()) {
            if dark {
                rgba(0xffffff17).into()
            } else {
                rgba(0x0f172a1a).into()
            }
        } else {
            pal.subtle_border
        };

        let make_spinner = |size_px: f32, color: Hsla| -> AnyElement {
            if reduce_motion {
                Icon::default()
                    .path("icons/loader-circle.svg")
                    .size(px(size_px))
                    .text_color(color)
                    .into_any_element()
            } else {
                gpui_kit::component::spinner::Spinner::new()
                    .icon(Icon::default().path("icons/loader-circle.svg"))
                    .with_size(gpui_kit::component::Size::Size(px(size_px)))
                    .color(color)
                    .ease(gpui_kit::linear)
                    .into_any_element()
            }
        };

        // 首帧解码完成前原位保留封面图/音频条，仅把播放按钮平滑切为全局 Spinner 并在 65ms 后柔和浮现提示胶囊，
        // 彻底消除点击播放瞬间画面闪黑/闪字再跳变的割裂感；WebView2 就绪上屏后停止 Spinner 零额外开销。
        let stage_inner: AnyElement = if is_audio {
            let dur_label = dur_text
                .as_ref()
                .map(|d| format!("0:00 / {d}"))
                .unwrap_or_default();
            let play_glyph: AnyElement = if is_loading_player {
                make_spinner(15.0, gpui_kit::white())
            } else {
                Icon::default()
                    .path("icons/play.svg")
                    .size(px(15.))
                    .ml(px(1.5))
                    .text_color(gpui_kit::white())
                    .into_any_element()
            };
            h_flex()
                .size_full()
                .px(px(14.))
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .flex_none()
                        .size(px(36.))
                        .rounded_full()
                        .bg(pal.accent)
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(!is_playing, |d| {
                            d.hover(move |s| s.bg(pal.accent.opacity(0.86)))
                        })
                        .child(play_glyph),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(6.))
                        .child(
                            h_flex()
                                .w_full()
                                .min_w_0()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(pal.text)
                                        .child(display_name.clone()),
                                )
                                .when(show_loading_hint, |d| {
                                    d.child(motion::animate_popover_dir(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(11.5))
                                            .text_color(pal.accent)
                                            .child(locale.text("audio_loading")),
                                        ("aud-load-hint", block_id),
                                        motion::PopoverDirection::Up(4.0),
                                    ))
                                })
                                .when(!show_loading_hint && !dur_label.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .flex_shrink_0()
                                            .font(theme::mono_font())
                                            .text_size(px(11.5))
                                            .text_color(pal.text_dimmed)
                                            .child(dur_label),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded_full()
                                .bg(pal.muted_surface),
                        ),
                )
                .into_any_element()
        } else if let Some(poster) = poster_img {
            let center_glyph: AnyElement = if is_loading_player {
                make_spinner(20.0, gpui_kit::white())
            } else {
                Icon::default()
                    .path("icons/play.svg")
                    .size(px(20.))
                    .ml(px(2.))
                    .text_color(gpui_kit::white())
                    .into_any_element()
            };
            // GPUI 的 overflow_hidden 仅按矩形裁切，封面图与半透明遮罩必须显式设 7px 内圆角以贴合外框 8px 圆角
            div()
                .relative()
                .size_full()
                .rounded(px(7.))
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(ImageSource::Render(poster.render_image.clone()))
                        .size_full()
                        .rounded(px(7.))
                        .object_fit(gpui_kit::ObjectFit::Contain),
                )
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(7.))
                        .bg(rgba(0x00000028))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .size(px(52.))
                                .rounded_full()
                                .bg(if is_loading_player {
                                    rgba(0x141518d6)
                                } else {
                                    rgba(0x141518b8)
                                })
                                .border_1()
                                .border_color(if is_loading_player {
                                    pal.accent.opacity(0.65)
                                } else {
                                    rgba(0xffffff3d).into()
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(!is_playing, |d| {
                                    d.hover(move |s| s.bg(pal.accent).border_color(pal.accent))
                                })
                                .child(center_glyph),
                        )
                        .when(show_loading_hint, |d| {
                            d.child(motion::animate_popover_dir(
                                div()
                                    .px(px(10.))
                                    .py(px(4.))
                                    .rounded_full()
                                    .bg(rgba(0x141518cc))
                                    .border_1()
                                    .border_color(rgba(0xffffff22))
                                    .text_size(px(11.5))
                                    .text_color(rgba(0xffffffd8))
                                    .child(locale.text("video_loading")),
                                ("vid-load-hint", block_id),
                                motion::PopoverDirection::Up(6.0),
                            ))
                        }),
                )
                .when_some(dur_text.clone(), |d, dur| {
                    d.child(
                        div()
                            .absolute()
                            .right(px(10.))
                            .bottom(px(10.))
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(6.))
                            .bg(rgba(0x141518cc))
                            .font(theme::mono_font())
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(gpui_kit::white())
                            .child(dur),
                    )
                })
                .into_any_element()
        } else {
            // 无封面态视频：贴合当前明暗主题的中性画布与浮起播放按钮，加载期间原地切换 Spinner 避免浅色主题闪黑
            let play_circle = if dark {
                let glyph: AnyElement = if is_loading_player {
                    make_spinner(20.0, gpui_kit::white())
                } else {
                    Icon::default()
                        .path("icons/play.svg")
                        .size(px(20.))
                        .ml(px(2.))
                        .text_color(gpui_kit::white())
                        .into_any_element()
                };
                div()
                    .size(px(52.))
                    .rounded_full()
                    .bg(rgba(0xffffff12))
                    .border_1()
                    .border_color(if is_loading_player {
                        pal.accent.opacity(0.65)
                    } else {
                        rgba(0xffffff22).into()
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(!is_playing, |d| {
                        d.hover(move |s| s.bg(pal.accent).border_color(pal.accent))
                    })
                    .child(glyph)
            } else {
                let glyph: AnyElement = if is_loading_player {
                    make_spinner(20.0, pal.accent)
                } else {
                    Icon::default()
                        .path("icons/play.svg")
                        .size(px(20.))
                        .ml(px(2.))
                        .into_any_element()
                };
                div()
                    .size(px(52.))
                    .rounded_full()
                    .bg(pal.card_surface)
                    .border_1()
                    .border_color(if is_loading_player {
                        pal.accent.opacity(0.55)
                    } else {
                        pal.border
                    })
                    .shadow(theme::card_shadow(cx))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(pal.text)
                    .when(!is_playing, |d| {
                        d.hover(move |s| {
                            s.bg(pal.accent)
                                .border_color(pal.accent)
                                .text_color(gpui_kit::white())
                        })
                    })
                    .child(glyph)
            };
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .px(px(20.))
                .child(play_circle)
                .child(if show_loading_hint {
                    motion::animate_popover_dir(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(pal.text_muted)
                            .child(locale.text("video_loading")),
                        ("vid-load-hint", block_id),
                        motion::PopoverDirection::Up(5.0),
                    )
                    .into_any_element()
                } else {
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(px(12.5))
                        .text_color(pal.text_muted)
                        .child(display_name.clone())
                        .into_any_element()
                })
                .when_some(dur_text.clone(), |d, dur| {
                    d.child(
                        div()
                            .absolute()
                            .right(px(10.))
                            .bottom(px(10.))
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(6.))
                            .bg(if dark {
                                rgba(0x00000088).into()
                            } else {
                                pal.card_surface.opacity(0.92)
                            })
                            .border_1()
                            .border_color(pal.subtle_border)
                            .font(theme::mono_font())
                            .text_size(px(11.))
                            .text_color(pal.text_muted)
                            .child(dur),
                    )
                })
                .into_any_element()
        };

        let viewport_el = div()
            .id(("vid-viewport", block_id))
            .relative()
            .w_full()
            .h(px(viewport_h))
            .rounded(px(8.))
            .bg(stage_bg)
            .border_1()
            .border_color(stage_border)
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .when(!is_playing && !self.presenting(), |d| {
                d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                    this.play_inline_video(block_id, src_for_play.clone(), cx);
                }))
            })
            .on_prepaint(move |bounds, _, _| {
                vbounds_slot.borrow_mut().insert(block_id, bounds);
            })
            .child(stage_inner);

        // 内嵌 10px 留白画布框：与 Mermaid / 白板卡片保持一致视觉节奏，同时让嵌入式 WebView2 永不裁坏 12px 卡片外圆角
        let body = div()
            .w_full()
            .p(px(10.))
            .child(viewport_el)
            .into_any_element();

        diagram_card_shell(
            ("vid-card", block_id),
            pal,
            is_editing_vid,
            brand_icon,
            display_name,
            (!meta_badge.is_empty()).then(|| meta_badge.into()),
            // 放映时隐藏卡片标题栏操作按钮（与 Mermaid / 白板一致）
            if self.presenting() {
                div().into_any_element()
            } else {
                actions_row
            },
            extra_top,
            body,
        )
    }

    /// `window`：需要画出条目的纵向区间（相对卡片顶部，像素）；条目很多时只画这段，其余换成等高占位。
    pub(super) fn render_toc_card(
        &self,
        block_id: u64,
        window: Option<(f32, f32)>,
        line_height: f32,
        pal: Palette,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let outline = self.doc_outline();
        let del_tip = locale.text("ctx_delete_block");
        let danger = cx.theme().danger;

        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .pb(px(6.))
            .mb(px(4.))
            .border_b_1()
            .border_color(pal.subtle_border)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text_muted)
                    .child(
                        lucide_icon("icons/table-of-contents.svg")
                            .size(px(13.5))
                            .text_color(pal.accent),
                    )
                    .child(locale.text("slash_toc")),
            )
            .child(
                div()
                    .id(("toc-del", block_id))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_color(pal.text_muted)
                    .hover(move |s| s.bg(danger.opacity(0.10)).text_color(danger))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(del_tip).build(window, cx)
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.delete_toc_block_by_id(block_id, window, cx);
                    }))
                    .child(lucide_icon("icons/trash.svg").size(px(12.5))),
            );

        let mut list = v_flex().w_full().gap(px(TOC_ROW_GAP));
        if outline.is_empty() {
            list = list.child(
                div()
                    .py(px(2.))
                    .text_size(px(13.))
                    .text_color(pal.text_dimmed)
                    .child(locale.text("outline_empty_title")),
            );
        } else {
            let min_level = outline.iter().map(|i| i.level).min().unwrap_or(1);
            let untitled = locale.text("untitled_heading");
            // 标题很多时（大文档的 [TOC]）每帧都排版全部条目会拖慢整篇：条目改为单行定高，
            // 只画 window 内的条目，上下用占位补足，卡片总高与全部画出时一致
            let count = outline.len();
            let row_h = line_height.round() + 6.0;
            let pitch = row_h + TOC_ROW_GAP;
            let virtual_rows = window.filter(|_| count > TOC_VIRTUAL_MIN_ITEMS);
            let (start, end) = match virtual_rows {
                Some(range) => toc_row_window(count, pitch, range),
                None => (0, count),
            };
            if start > 0 {
                list = list.child(div().w_full().flex_none().h(px(toc_spacer_height(start, pitch))));
            }
            for item in &outline[start..end] {
                let target = item.block_index;
                let is_empty = item.title.is_empty();
                let label = if is_empty {
                    untitled.to_string()
                } else {
                    item.title.clone()
                };
                list = list.child(
                    div()
                        .id((
                            "toc-item",
                            block_id.wrapping_mul(100_003).wrapping_add(target as u64),
                        ))
                        .w_full()
                        .pl(px(6. + f32::from(item.level.saturating_sub(min_level)) * 16.))
                        .pr(px(8.))
                        .py(px(3.))
                        .rounded(px(5.))
                        .text_color(if is_empty { pal.text_dimmed } else { pal.accent })
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.hover_bg))
                        .when(virtual_rows.is_some(), |d| {
                            d.flex_none().h(px(row_h)).line_height(px(line_height.round())).truncate()
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.jump_to_outline_block(target, window, cx);
                        }))
                        .child(label),
                );
            }
            if end < count {
                list = list.child(div().w_full().flex_none().h(px(toc_spacer_height(count - end, pitch))));
            }
        }

        v_flex()
            .id(("toc-card", block_id))
            .w_full()
            .px(px(14.))
            .py(px(10.))
            .rounded(px(10.))
            .bg(pal.code_bg)
            .border_1()
            .border_color(pal.code_border)
            .child(header)
            .child(list)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_math_block_card(
        &self,
        idx: usize,
        block: &RichBlock,
        block_id: u64,
        mut rendered: AnyElement,
        is_cursor_in_this: bool,
        font_size: f32,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
            // 公式块：光标不在块里时只显示公式（点一下进入编辑）；编辑时源码卡片下面实时预览。
            // 还没出图、没有 WebView2 时照常显示源码，TeX 写错时源码下面给出错误信息。
            if let RichBlock::MathBlock { tex, .. } = block {
                let mut status = mermaid_engine::render_math(tex, true, font_size, pal.text, window.scale_factor(), cx);
                let last_good = self.last_math_preview.borrow().get(&block_id).cloned();
                match (&status, &last_good) {
                    (MathStatus::Ready(math), _) => {
                        self.last_math_preview.borrow_mut().insert(block_id, math.clone());
                    }
                    // 新公式还在排队：先接着显示上一张
                    (MathStatus::Pending, Some(prev)) => status = MathStatus::Ready(prev.clone()),
                    _ => {}
                }
                let formula = |math: &mermaid_engine::MathImage| {
                    div()
                        .w_full()
                        .flex()
                        .justify_center()
                        .overflow_hidden()
                        .py(px(6.))
                        .child(
                            img(ImageSource::Render(math.cached.render_image.clone()))
                                .flex_none()
                                .w(px(math.width))
                                .h(px(math.height)),
                        )
                };
                let tex_len = tex.len();
                match status {
                    MathStatus::Ready(math) if !is_cursor_in_this => {
                        rendered = formula(&math)
                            .id(("math-preview", block_id))
                            .rounded(px(10.))
                            .border_1()
                            .border_color(transparent_black())
                            .cursor_pointer()
                            .hover(move |s| s.bg(pal.code_bg.opacity(0.60)).border_color(pal.code_border))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.place_caret(LeafAddr::Block(idx), Caret::new(tex_len), false);
                                    window.focus(&this.focus_handle, cx);
                                    cx.notify();
                                }),
                            )
                            .into_any_element();
                    }
                    MathStatus::Ready(math) => {
                        rendered = v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(6.))
                            .child(rendered)
                            .child(
                                div()
                                    .w_full()
                                    .rounded(px(8.))
                                    .bg(pal.muted_surface)
                                    .border_1()
                                    .border_color(pal.subtle_border)
                                    .py(px(4.))
                                    .child(formula(&math)),
                            )
                            .into_any_element();
                    }
                    MathStatus::Failed(err) => {
                        // 错误提示占住上一张图的高度（正在敲 rac{ 这类半截公式时块不跳）
                        let hold = last_good.as_ref().map_or(0.0, |m| m.height + 12.0);
                        rendered = v_flex()
                            .w_full()
                            .min_w_0()
                            .gap(px(4.))
                            .child(rendered)
                            .child(
                                div()
                                    .w_full()
                                    .min_h(px(hold))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .child(err),
                            )
                            .into_any_element();
                    }
                    MathStatus::Pending => {}
                }
            }

        rendered
    }
}

/// 目录条目超过这个数才按视口虚拟化（条目改为单行定高）；常见文档保持原样可换行
const TOC_VIRTUAL_MIN_ITEMS: usize = 200;
/// 目录条目之间的间距
const TOC_ROW_GAP: f32 = 2.0;

/// 目录虚拟化时要画的条目下标区间 `[start, end)`：`range` 为相对卡片顶部的纵向像素区间，`pitch` 为条目高 + 间距
fn toc_row_window(count: usize, pitch: f32, (from, to): (f32, f32)) -> (usize, usize) {
    let start = ((from.max(0.0) / pitch).floor() as usize).min(count);
    let end = ((to.max(0.0) / pitch).ceil() as usize + 1).clamp(start, count);
    (start, end)
}

/// 顶替 `rows` 个条目的占位高度：占位与相邻条目之间还隔着一个间距，所以少算一个
fn toc_spacer_height(rows: usize, pitch: f32) -> f32 {
    rows as f32 * pitch - TOC_ROW_GAP
}

/// 把 Mermaid 图里拆出来的文字用 GPUI 原生绘制（DirectWrite，与正文同一套 hinting 与对比度增强）。
/// 位置与 `img` 的 object-fit: contain 一致：卡片被挤窄时图和字一起等比缩小。
fn paint_diagram_labels(
    bounds: Bounds<Pixels>,
    w: f32,
    h: f32,
    labels: &[DiagramLabel],
    window: &mut Window,
    cx: &mut App,
) {
    let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if bw <= 0.0 || bh <= 0.0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let k = (bw / w).min(bh / h);
    // 图正好按原尺寸显示时 k = 1；只在卡片变窄、新宽度的图还没画好的过渡帧里 k < 1。
    // 过渡帧的字号取 0.5px 一档，拖动窗口时不必每帧按新字号重新排版、光栅化字形
    let transitional = (k - 1.0).abs() > 1e-3;
    let ox = f32::from(bounds.left()) + (bw - w * k) / 2.0;
    let oy = f32::from(bounds.top()) + (bh - h * k) / 2.0;
    // 文字裁在图的范围内：mermaid-svg 偶尔把便签排出画布边缘，位图那边会被裁掉，文字也要一样
    let image_rect = Bounds::new(point(px(ox), px(oy)), gpui_kit::size(px(w * k), px(h * k)));
    window.with_content_mask(Some(ContentMask { bounds: image_rect }), |window| {
        for label in labels {
            let mut font = gpui_kit::font(label.family.clone());
            font.weight = FontWeight(f32::from(label.weight));
            if label.italic {
                font.style = FontStyle::Italic;
            }
            let run = TextRun {
                len: label.text.len(),
                font,
                color: rgba(label.rgba).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let size = if transitional { ((label.size * k) * 2.0).round().max(1.0) / 2.0 } else { label.size };
            let shaped = window.text_system().shape_line(label.text.clone(), px(size), &[run], None);
            let line_w = f32::from(shaped.width);
            let shift = match label.anchor {
                LabelAnchor::Start => 0.0,
                LabelAnchor::Middle => line_w / 2.0,
                LabelAnchor::End => line_w,
            };
            let top = px(oy + label.baseline * k) - shaped.ascent;
            let line_h = shaped.ascent + shaped.descent;
            let _ = shaped.paint(point(px(ox + label.x * k - shift), top), line_h, TextAlign::Left, None, window, cx);
        }
    });
}

/// 估算软换行等宽代码编辑器在给定可用宽度下占用的可视行数（模拟标点/空格断行并计入宽字符宽度）。
fn estimate_wrapped_editor_rows(
    text: &str,
    avail_width_px: f32,
    ascii_char_w: f32,
    min_rows: usize,
    max_rows: usize,
) -> usize {
    let avail = avail_width_px.max(ascii_char_w * 8.0);
    let wide_w = ascii_char_w * 1.8;
    let char_w = |ch: char| -> f32 {
        if ch == '\t' {
            ascii_char_w * 4.0
        } else if ch.is_ascii() {
            ascii_char_w
        } else {
            wide_w
        }
    };
    let is_break_after = |ch: char| -> bool {
        ch.is_whitespace() || matches!(ch, '/' | '\\' | '-' | '_' | '?' | '&' | '=' | '"' | '\'' | '>' | ',' | ';')
    };

    let mut total_rows = 0usize;
    for logical_line in text.split('\n') {
        if logical_line.is_empty() {
            total_rows += 1;
            continue;
        }
        let mut line_rows = 1usize;
        let mut cur_w = 0.0f32;
        let mut seg_w = 0.0f32;
        let flush_segment = |seg_w: &mut f32, cur_w: &mut f32, line_rows: &mut usize| {
            let mut w = *seg_w;
            *seg_w = 0.0;
            if w <= 0.0 {
                return;
            }
            if *cur_w > 0.0 && *cur_w + w > avail {
                *line_rows += 1;
                *cur_w = 0.0;
            }
            while w > avail {
                *line_rows += 1;
                w -= avail;
            }
            *cur_w += w;
        };
        for ch in logical_line.chars() {
            seg_w += char_w(ch);
            if is_break_after(ch) {
                flush_segment(&mut seg_w, &mut cur_w, &mut line_rows);
            }
        }
        flush_segment(&mut seg_w, &mut cur_w, &mut line_rows);
        total_rows += line_rows;
    }
    total_rows.clamp(min_rows, max_rows)
}

#[cfg(test)]
mod toc_window_tests {
    use super::*;

    /// 与 v_flex + gap 的排版一致：子元素高度之和加上 (子元素数 - 1) 个间距
    fn list_height(count: usize, row_h: f32, range: (f32, f32)) -> f32 {
        let pitch = row_h + TOC_ROW_GAP;
        let (start, end) = toc_row_window(count, pitch, range);
        let mut heights = Vec::new();
        if start > 0 {
            heights.push(toc_spacer_height(start, pitch));
        }
        heights.extend(std::iter::repeat_n(row_h, end - start));
        if end < count {
            heights.push(toc_spacer_height(count - end, pitch));
        }
        heights.iter().sum::<f32>() + (heights.len().saturating_sub(1)) as f32 * TOC_ROW_GAP
    }

    #[test]
    fn virtual_toc_keeps_total_height_wherever_the_window_is() {
        let (count, row_h) = (7_500, 34.0);
        let full = count as f32 * row_h + (count - 1) as f32 * TOC_ROW_GAP;
        for range in [(-5_000.0, -1_000.0), (-400.0, 1_600.0), (40_000.0, 42_400.0), (1e9, 1e9 + 2_000.0)] {
            assert!((list_height(count, row_h, range) - full).abs() < 0.5, "range {range:?}");
        }
    }

    #[test]
    fn virtual_toc_draws_only_rows_near_the_window() {
        let pitch = 36.0;
        assert_eq!(toc_row_window(7_500, pitch, (-800.0, 1_600.0)), (0, 46));
        let (start, end) = toc_row_window(7_500, pitch, (36_000.0, 38_400.0));
        assert_eq!(start, 1_000);
        assert!(end - start < 80);
        assert_eq!(toc_row_window(7_500, pitch, (1e9, 1e9 + 10.0)), (7_500, 7_500));
    }

    #[test]
    fn wrapped_editor_rows_accounts_for_soft_wrap_and_cjk() {
        let short = r#"<video src="demo.mp4" controls></video>"#;
        assert_eq!(super::estimate_wrapped_editor_rows(short, 680.0, 8.8, 1, 8), 1);
        assert_eq!(super::estimate_wrapped_editor_rows(short, 680.0, 8.8, 2, 8), 2);

        let long_cjk = r#"<video src="C:/Users/JackChen/Videos/Plume/2026/12/13/守望先锋-2026-03-25-16-37-38-dbc822006c354c02.mp4" controls></video>"#;
        assert!(super::estimate_wrapped_editor_rows(long_cjk, 720.0, 8.8, 2, 8) >= 2);
        assert!(super::estimate_wrapped_editor_rows(long_cjk, 420.0, 8.8, 2, 8) >= 3);

        let multiline = "<video controls>\n  <source src=\"a.mp4\" />\n</video>";
        assert_eq!(super::estimate_wrapped_editor_rows(multiline, 680.0, 8.8, 2, 8), 3);

        let huge = "a\n".repeat(20);
        assert_eq!(super::estimate_wrapped_editor_rows(&huge, 680.0, 8.8, 2, 8), 8);
    }
}
