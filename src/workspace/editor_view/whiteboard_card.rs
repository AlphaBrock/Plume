//! Markdown 编辑区白板阅读态卡片：
//! - 复用 `media_cards::diagram_card_shell`，与 Mermaid 卡片在浅色/深色/毛玻璃主题下视觉完全统一；
//! - 零常驻交互状态：不实例化 `Editor` 或 `Renderer`，通过 `whiteboard_engine` 后台光栅化预览；
//! - 按 `(block_id, doc.revision, dark, font_epoch)` 缓存 `src_key`、沿用上一张成图防高度抖动、按实测宽度清晰光栅化；
//! - 标题栏右侧统一纯图标 + tooltip（放大查看、复制图片、复制源码、上传图床、编辑白板），双击主体进入编辑会话；
//! - 上传到图床（或本地留存）的 `.excalidraw.svg` 图片段落同样显示成白板卡片：从 SVG 里取回场景，
//!   和内联白板走同一套透明画布光栅化，取不到场景时退回图片缓存里的位图。

use std::path::Path;
use std::sync::Arc;

use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Icon, WindowExt, h_flex};
use gpui_kit::{
    AnyElement, ClipboardItem, Context, ImageSource, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, StatefulInteractiveElement, Styled, Window, div, img, prelude::*,
    px,
};

use crate::markdown::richtext::RichBlock;
use crate::media::image_cache::{self, ImageLookup};
use crate::media::vector_view::VectorView;
use crate::media::whiteboard_engine::{self, WhiteboardStatus};
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::whiteboard::codec::svg_embed;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::editor_view::media_cards::{diagram_card_shell, diagram_icon_btn};

/// 改前那张图量到实际宽度之前先按多宽画
const BEFORE_EST_WIDTH: f32 = 680.;

/// 白板图片（`.excalidraw.svg`）里取出的场景：按图片缓存里那张图的指针记账，
/// 图被重新加载（本地文件改过）时指针变了就重读一次
#[derive(Default)]
pub(in crate::workspace) struct WbImageScene {
    img_ptr: usize,
    loading: bool,
    source: Option<Arc<str>>,
    /// `(dark, font_epoch, src_key)`：滚动时不必每帧重哈希整段 JSON
    key: Option<(bool, u64, u64)>,
}

/// 白板预览主体：画面元素 + 是否有内容 + 是否还在出图
struct BoardPreview {
    el: AnyElement,
    has_content: bool,
    is_rendering: bool,
}

/// 段落里那张图是不是白板图片：文件名是 `.excalidraw.svg`，或已加载的 SVG 里带着场景数据
/// （图床可能改名）。顺带触发图片加载。
pub(super) fn is_whiteboard_image(url: &str, base_dir: Option<&Path>) -> bool {
    if svg_embed::is_excalidraw_svg_uri(url) {
        let _ = image_cache::lookup_image_or_load(url, base_dir);
        return true;
    }
    let clean = url.split(['#', '?']).next().unwrap_or(url);
    if !clean.to_ascii_lowercase().ends_with(".svg") {
        return false;
    }
    matches!(image_cache::lookup_image_or_load(url, base_dir), ImageLookup::Ready(img) if img.has_embedded_scene)
}

/// 画面按卡片宽度和白板视口高度等比收住
fn fit_size(w: f32, h: f32, avail_w: f32) -> (f32, f32) {
    let fit = (avail_w.max(1.0) / w.max(1.0))
        .min(whiteboard_engine::BOARD_MAX_VIEW_HEIGHT / h.max(1.0))
        .min(1.0);
    ((w * fit).max(1.0), (h * fit).max(1.0))
}

fn picture(image: Arc<gpui_kit::RenderImage>, w: f32, h: f32) -> AnyElement {
    div()
        .w_full()
        .py(px(12.))
        .flex()
        .justify_center()
        .child(
            div()
                .w(px(w))
                .h(px(h))
                .rounded(px(6.))
                .overflow_hidden()
                .child(img(ImageSource::Render(image)).size_full()),
        )
        .into_any_element()
}

fn status_line(text: &'static str, pal: Palette) -> AnyElement {
    div()
        .w_full()
        .py(px(24.))
        .flex()
        .justify_center()
        .text_size(px(12.5))
        .text_color(pal.text_muted)
        .child(text)
        .into_any_element()
}

fn separator(pal: Palette) -> AnyElement {
    div()
        .w(px(1.))
        .h(px(13.))
        .mx(px(4.))
        .bg(pal.subtle_border)
        .into_any_element()
}

/// 左侧手柄已经是白板的笔头：标题用「图形」，编辑按钮用方框里的笔，一行里不再重复三个笔头
fn brand_icon(pal: Palette) -> AnyElement {
    Icon::default()
        .path("icons/shapes.svg")
        .size(px(14.))
        .text_color(pal.accent)
        .into_any_element()
}

impl MarkdownWorkspace {
    /// 白板预览：沿用上一张成图防高度抖动，按实测宽度光栅化
    #[allow(clippy::too_many_arguments)]
    fn board_preview(
        &self,
        block_id: u64,
        src_key: u64,
        code: &str,
        pal: Palette,
        dark: bool,
        locale: Locale,
        scale: f32,
        avail_w: f32,
        cx: &mut Context<Self>,
    ) -> BoardPreview {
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
        let el = match status {
            // 与 Mermaid 卡片同样的画布约束：宽不超过可用宽度、高不超过白板视口上限，等比缩放居中
            // （旧宽度的回退图在新图画好前也按这套约束顶上，不会忽大忽小）
            WhiteboardStatus::Ready(diagram) => {
                let (w, h) = fit_size(diagram.width, diagram.height, avail_w);
                picture(diagram.cached.render_image.clone(), w, h)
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
                        .path("icons/shapes.svg")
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
            WhiteboardStatus::Rendering => status_line(locale.text("wb_rendering"), pal),
            WhiteboardStatus::Error(err) => div()
                .w_full()
                .py(px(16.))
                .px(px(14.))
                .text_size(px(12.5))
                .text_color(cx.theme().danger)
                .child(locale.format("wb_card_error", "reason", &err.display(locale)))
                .into_any_element(),
        };
        BoardPreview {
            el,
            has_content,
            is_rendering,
        }
    }

    /// 卡片主体：量出实际可用宽度回写（下一帧按它清晰光栅化），双击进入编辑
    fn board_body(
        &self,
        block_id: u64,
        avail_w: f32,
        content: AnyElement,
        on_double_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let avail_sink = self.whiteboard_avail_w.clone();
        let view = cx.entity().downgrade();
        div()
            .id(("wb-card-body", block_id))
            .w_full()
            .px(px(14.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 {
                        on_double_click(this, window, cx);
                    }
                }),
            )
            .child(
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
                    .child(div().w_full().child(content)),
            )
            .into_any_element()
    }

    /// 在图片查看器里放大看白板：后台出图，放大时重画看得见的那一块
    pub(in crate::workspace) fn open_board_in_viewer(&mut self, code: String, window: &mut Window, cx: &mut Context<Self>) {
        let dark = crate::ui::theme::is_dark(cx);
        let locale = Self::locale(cx);
        self.open_rendered_lightbox(
            locale.text("wb_title").to_string(),
            move || VectorView::board(&code, dark).map_err(|err| err.display(locale).to_string()),
            window,
            cx,
        );
    }

    fn board_src_key(&self, block_id: u64, code: &str, dark: bool, font_epoch: u64) -> u64 {
        let doc_rev = self.doc.revision;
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
    }

    fn measured_avail_w(&self, block_id: u64, est_avail_w: f32) -> f32 {
        self.whiteboard_avail_w
            .borrow()
            .get(&block_id)
            .copied()
            .unwrap_or(est_avail_w)
    }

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
        let avail_w = self.measured_avail_w(block_id, est_avail_w);
        let font_epoch = crate::whiteboard::platform::hand_font_epoch();
        let src_key = self.board_src_key(block_id, code, dark, font_epoch);
        let preview = self.board_preview(block_id, src_key, code, pal, dark, locale, scale, avail_w, cx);
        let has_content = preview.has_content;
        let show_picgo = self.is_picgo_upload_enabled() && has_content;
        let block_code = move |this: &Self| {
            this.doc.blocks.iter().find_map(|b| match b {
                RichBlock::CodeBlock { id, code, .. } if *id == block_id => Some(code.clone()),
                _ => None,
            })
        };

        let zoom_btn = diagram_icon_btn(
            ("wb-card-zoom", block_id),
            "icons/maximize-2.svg",
            has_content,
            locale.text("image_zoom"),
            pal,
        )
        .when(has_content, |btn| {
            btn.on_click(cx.listener(move |this, _, window, cx| {
                if let Some(code) = block_code(this) {
                    this.open_board_in_viewer(code, window, cx);
                }
            }))
        });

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
            if let Some(raw) = block_code(this) {
                cx.write_to_clipboard(ClipboardItem::new_string(raw));
                window.push_notification(
                    Notification::success(Self::locale(cx).text("copied_notice")),
                    cx,
                );
            }
        }));

        let edit_btn = diagram_icon_btn(
            ("wb-card-edit", block_id),
            "icons/square-pen.svg",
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
            .child(zoom_btn)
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
            .child(separator(pal))
            .child(edit_btn)
            .into_any_element();

        let body = self.board_body(
            block_id,
            avail_w,
            preview.el,
            move |this, window, cx| this.open_whiteboard_block_editor(block_id, window, cx),
            cx,
        );

        diagram_card_shell(
            ("wb-card", block_id),
            pal,
            false,
            brand_icon(pal),
            locale.text("wb_title"),
            preview.is_rendering.then(|| locale.text("wb_rendering").into()),
            // 放映时不要卡片上的操作按钮
            if self.presenting() { div().into_any_element() } else { actions_row },
            None,
            body,
        )
    }

    /// 审阅 AI 改动时显示的改前那张图：只能看，双击放大。`block_id` 是留底那份旧块自己的编号
    pub(super) fn render_whiteboard_before(
        &self,
        block_id: u64,
        code: &str,
        pal: Palette,
        locale: Locale,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = crate::ui::theme::is_dark(cx);
        let avail_w = self.measured_avail_w(block_id, BEFORE_EST_WIDTH);
        let font_epoch = crate::whiteboard::platform::hand_font_epoch();
        let src_key = self.board_src_key(block_id, code, dark, font_epoch);
        let preview = self.board_preview(block_id, src_key, code, pal, dark, locale, window.scale_factor(), avail_w, cx);
        let source = code.to_string();
        let body = self.board_body(
            block_id,
            avail_w,
            preview.el,
            move |this, window, cx| this.open_board_in_viewer(source.clone(), window, cx),
            cx,
        );
        diagram_card_shell(
            ("wb-before", block_id),
            pal,
            false,
            brand_icon(pal),
            format!("{} · {}", locale.text("wb_title"), locale.text("wb_before")),
            preview.is_rendering.then(|| locale.text("wb_rendering").into()),
            div().into_any_element(),
            None,
            body,
        )
    }

    /// 卡片已经从这张白板图片里取出的场景 JSON（没取过或取不到为 `None`）
    pub(in crate::workspace) fn whiteboard_image_scene_source(&self, url: &str) -> Option<Arc<str>> {
        self.wb_image_scenes.borrow().get(url)?.source.clone()
    }

    /// 白板图片里的场景：图片缓存里有图（远程图此时已落盘）后后台读一次 SVG 取出场景
    fn whiteboard_image_scene(
        &self,
        url: &str,
        base_dir: Option<&Path>,
        cached: Option<&Arc<image_cache::CachedImage>>,
        dark: bool,
        cx: &mut Context<Self>,
    ) -> Option<(Arc<str>, u64)> {
        let ptr = cached.map_or(0, |img| Arc::as_ptr(img) as usize);
        let mut scenes = self.wb_image_scenes.borrow_mut();
        let entry = scenes.entry(url.to_string()).or_default();
        if ptr != 0 && entry.img_ptr != ptr {
            entry.img_ptr = ptr;
            entry.loading = true;
            let url_owned = url.to_string();
            let base = base_dir.map(Path::to_path_buf);
            cx.spawn(async move |this, cx| {
                let url_for_read = url_owned.clone();
                let scene = cx
                    .background_spawn(async move {
                        image_cache::read_source_bytes(&url_for_read, base.as_deref())
                            .ok()
                            .and_then(|bytes| whiteboard_engine::scene_from_svg(&bytes))
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(st) = this.wb_image_scenes.borrow_mut().get_mut(&url_owned)
                        && st.img_ptr == ptr
                    {
                        st.loading = false;
                        st.key = None;
                        st.source = scene.map(Arc::from);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        let source = entry.source.clone()?;
        let font_epoch = crate::whiteboard::platform::hand_font_epoch();
        let key = match entry.key {
            Some((d, e, k)) if d == dark && e == font_epoch => k,
            _ => {
                let k = whiteboard_engine::compute_source_key(&source, dark, font_epoch);
                entry.key = Some((dark, font_epoch, k));
                k
            }
        };
        Some((source, key))
    }

    /// 上传到图床 / 本地留存的白板图片（`.excalidraw.svg`）：和内联白板同一个卡片壳与画布
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_whiteboard_image_card(
        &self,
        block_id: u64,
        alt: &str,
        url: &str,
        base_dir: Option<&Path>,
        pal: Palette,
        dark: bool,
        locale: Locale,
        scale: f32,
        est_avail_w: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let avail_w = self.measured_avail_w(block_id, est_avail_w);
        let cached = image_cache::get_cached_image(url, base_dir);
        let scene = self.whiteboard_image_scene(url, base_dir, cached.as_ref(), dark, cx);
        let (content, has_content, is_rendering) = match (&scene, &cached) {
            (Some((source, key)), _) => {
                let p = self.board_preview(block_id, *key, source, pal, dark, locale, scale, avail_w, cx);
                (p.el, p.has_content, p.is_rendering)
            }
            // 取不到场景（别的工具画的、读不到原文件）：显示图片缓存里那张位图
            (None, Some(img)) => {
                let (w, h) = fit_size(img.logical_width, img.logical_height, avail_w);
                (picture(img.render_image.clone(), w, h), true, false)
            }
            (None, None) => {
                let failed = matches!(
                    image_cache::lookup_image_or_load(url, base_dir),
                    ImageLookup::Failed
                );
                if failed {
                    (status_line(locale.text("image_load_failed"), pal), false, false)
                } else {
                    (status_line(locale.text("wb_rendering"), pal), false, true)
                }
            }
        };
        let scene_source = scene.map(|(source, _)| source);

        let zoom_btn = {
            let (url, alt, source) = (url.to_string(), alt.to_string(), scene_source.clone());
            diagram_icon_btn(
                ("wb-img-card-zoom", block_id),
                "icons/maximize-2.svg",
                has_content,
                locale.text("image_zoom"),
                pal,
            )
            .when(has_content, |btn| {
                btn.on_click(cx.listener(move |this, _, window, cx| match &source {
                    Some(source) => this.open_board_in_viewer(source.to_string(), window, cx),
                    None => this.open_image_lightbox(url.clone(), alt.clone(), window, cx),
                }))
            })
        };

        let copy_img_btn = {
            let (url, source) = (url.to_string(), scene_source.clone());
            diagram_icon_btn(
                ("wb-img-card-copy-img", block_id),
                "icons/image.svg",
                has_content,
                locale.text("wb_copy_image"),
                pal,
            )
            .when(has_content, |btn| {
                btn.on_click(cx.listener(move |this, _, window, cx| match &source {
                    Some(source) => this.copy_whiteboard_source_image(source.to_string(), window, cx),
                    None => this.copy_image_to_clipboard(url.clone(), window, cx),
                }))
            })
        };

        let copy_md_btn = diagram_icon_btn(
            ("wb-img-card-copy-md", block_id),
            "icons/copy.svg",
            true,
            locale.text("copy_markdown"),
            pal,
        )
        .on_click(cx.listener(move |this, _, window, cx| {
            let md = this.doc.blocks.iter().find_map(|b| match b {
                RichBlock::Paragraph { id, content, .. } if *id == block_id => {
                    Some(content.src().trim().to_string())
                }
                _ => None,
            });
            if let Some(md) = md {
                cx.write_to_clipboard(ClipboardItem::new_string(md));
                window.push_notification(
                    Notification::success(Self::locale(cx).text("copied_notice")),
                    cx,
                );
            }
        }));

        let edit = {
            let (url, alt) = (url.to_string(), alt.to_string());
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.open_excalidraw_svg_image_editor(block_id, alt.clone(), url.clone(), window, cx);
            }
        };
        let edit_for_btn = edit.clone();
        let edit_btn = diagram_icon_btn(
            ("wb-img-card-edit", block_id),
            "icons/square-pen.svg",
            true,
            locale.text("wb_edit"),
            pal,
        )
        .on_click(cx.listener(move |this, _, window, cx| edit_for_btn(this, window, cx)));

        let actions_row = h_flex()
            .items_center()
            .gap(px(2.))
            .child(zoom_btn)
            .child(copy_img_btn)
            .child(copy_md_btn)
            .child(separator(pal))
            .child(edit_btn)
            .into_any_element();

        let body = self.board_body(block_id, avail_w, content, edit, cx);
        let title = if alt.trim().is_empty() {
            locale.text("wb_title").to_string()
        } else {
            alt.trim().to_string()
        };

        diagram_card_shell(
            ("wb-img-card", block_id),
            pal,
            false,
            brand_icon(pal),
            title,
            is_rendering.then(|| locale.text("wb_rendering").into()),
            // 放映时不要卡片上的操作按钮
            if self.presenting() { div().into_any_element() } else { actions_row },
            None,
            body,
        )
    }
}
