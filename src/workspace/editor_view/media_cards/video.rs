//! 行内视频卡片：播放、封面、源码编辑与外部打开。

use std::path::{Path, PathBuf};

use gpui_kit::{
    AnyElement, ClipboardItem, Context, FontWeight, Hsla, ImageSource, InteractiveElement,
    IntoElement, MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window, div, img,
    px, rgb, rgba,
};
use gpui_kit::component::{
    ActiveTheme, ElementExt, Icon, Sizable, WindowExt, h_flex, v_flex,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;

use crate::markdown::richtext::RichBlock;
use crate::media::{image_cache, video_player};
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::ops::transcribe_ops::TranscribePhase;
use crate::workspace::substates::asr::AsrDownloadTarget;

use super::{diagram_card_shell, diagram_icon_btn, estimate_wrapped_editor_rows};

impl MarkdownWorkspace {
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

    #[allow(clippy::too_many_arguments)]
    pub(in crate::workspace::editor_view) fn render_video_card(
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

        let transcribe_btn = Self::can_transcribe(&video_src).then(|| {
            let free = self.asr.transcribe.is_none();
            let src = video_src.clone();
            let tip = if free || self.transcribing(block_id).is_some() {
                locale.text("asr_tr_start")
            } else {
                locale.text("asr_tr_busy")
            };
            diagram_icon_btn(("vid-transcribe", block_id), "icons/scroll-text.svg", free, tip, pal)
                .when(!free, |d| {
                    d.tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
                })
                .when(free, |d| {
                    d.on_click(cx.listener(move |this, _, window, cx| {
                        this.start_transcribe(block_id, src.clone(), window, cx);
                    }))
                })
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
            .children(transcribe_btn)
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
                text_field::editor(&self.video_source_input)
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
            .child(viewport_el);
        let body = v_flex()
            .w_full()
            .child(body)
            .children(self.render_transcribe_row(block_id, pal, locale, window, cx))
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

    /// 卡片下沿的转写进度：细进度线、状态文字、取消；缺模型时在这里下载。
    fn render_transcribe_row(
        &self,
        block_id: u64,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let task = self.transcribing(block_id).filter(|_| !self.presenting());
        let id = ("vid-transcribe-row", block_id);
        let progress = motion::reveal_progress(id, task.is_some(), window, cx)?;
        let mut fraction = None;
        let mut download = None;
        let (text, detail) = match task.map(|t| (&t.phase, t.lang)) {
            Some((TranscribePhase::Running(p), lang)) => {
                fraction = p.fraction();
                let text = if p.held {
                    locale.text("asr_tr_held").to_string()
                } else if !p.started() {
                    locale.text("asr_tr_preparing").to_string()
                } else {
                    locale.format("asr_tr_running", "lang", &lang.compact_label())
                };
                let left = p.left_secs().filter(|_| !p.held).map(|secs| match secs {
                    0..60 => locale.format("asr_tr_left_sec", "n", &secs.max(1)),
                    _ => locale.format("asr_tr_left_min", "n", &secs.div_ceil(60)),
                });
                let pct = fraction.map(|f| format!("{:.0}%", (f * 100.0).floor()));
                (text, [pct, left].into_iter().flatten().collect::<Vec<_>>().join(" · "))
            }
            Some((TranscribePhase::NeedsModel, lang)) => match &self.asr.download {
                Some(dl) => {
                    fraction = Some(f32::from(dl.pct) / 100.0);
                    (locale.format("asr_bar_downloading", "pct", &dl.pct), String::new())
                }
                None => {
                    download = Some(lang);
                    let mib = lang.model_id().approx_download_mib()
                        + crate::asr::models::AsrModelId::SileroVad.approx_download_mib();
                    (locale.format("asr_bar_need_model", "size", &format!("{mib:.0}")), String::new())
                }
            },
            Some((TranscribePhase::Writing(_), _)) => (locale.text("asr_tr_writing").to_string(), String::new()),
            // 正在收起
            None => (String::new(), String::new()),
        };
        let row = v_flex()
            .w_full()
            .child(
                div().w_full().h(px(2.)).bg(pal.subtle_border).children(
                    fraction.map(|f| div().h_full().w(gpui_kit::relative(f)).bg(pal.accent)),
                ),
            )
            .child(
                h_flex()
                    .w_full()
                    .h(px(34.))
                    .pl(px(12.))
                    .pr(px(6.))
                    .gap(px(8.))
                    .text_size(px(12.))
                    .text_color(pal.text_muted)
                    .child(div().flex_1().min_w_0().truncate().child(text))
                    .when(!detail.is_empty(), |d| {
                        d.child(div().flex_none().text_color(pal.text_dimmed).child(detail))
                    })
                    .when_some(download, |d, lang| {
                        d.child(
                            Button::new(("vid-transcribe-download", block_id))
                                .primary()
                                .small()
                                .rounded_full()
                                .label(locale.text("asr_bar_download_btn"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    #[cfg(windows)]
                                    this.start_download_asr_models(AsrDownloadTarget::Language(lang), None, window, cx);
                                    #[cfg(not(windows))]
                                    let _ = (this, lang, window, cx);
                                })),
                        )
                    })
                    .child(
                        diagram_icon_btn(("vid-transcribe-cancel", block_id), "icons/x.svg", true, locale.text("asr_tr_cancel"), pal)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_transcribe(cx))),
                    ),
            );
        Some(motion::reveal_at(id, progress, row))
    }
}
