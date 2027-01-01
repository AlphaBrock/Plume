//! Mermaid 图表卡片与公式块卡片：两者都由图表引擎出图，再把图和文字画出来。

use gpui_kit::{
    Anchor, AnyElement, App, Bounds, ClipboardItem, ContentMask, Context, FontStyle, FontWeight, Hsla, ImageSource,
    InteractiveElement, IntoElement, MouseButton, MouseDownEvent, ParentElement, Pixels,
    StatefulInteractiveElement, Styled, TextAlign, TextRun, Window, canvas, div, img, point, px, rgb,
    rgba, transparent_black,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{ActiveTheme, Icon, WindowExt, h_flex, v_flex};
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;

use crate::markdown::lang;
use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::media::mermaid_engine::{self, DiagramLabel, LabelAnchor, MathStatus, MermaidStatus};
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::workspace::chrome::menu::menu_key;
use crate::workspace::MarkdownWorkspace;

use super::{diagram_card_shell, diagram_icon_btn};

/// 画好的图表，以及它现在的状态
pub(super) struct MermaidFigure {
    pub(super) el: AnyElement,
    drawn: bool,
    /// 能逐步播放的时序图
    playable: bool,
    rendering: bool,
}

/// 居中的公式图
pub(super) fn math_figure(math: &mermaid_engine::MathImage) -> gpui_kit::Div {
    div().w_full().flex().justify_center().overflow_hidden().py(px(6.)).child(
        img(ImageSource::Render(math.cached.render_image.clone())).flex_none().w(px(math.width)).h(px(math.height)),
    )
}

/// 标题栏上的「复制源码」
pub(super) fn card_copy_btn(
    block_id: u64,
    code_for_copy: String,
    pal: Palette,
    locale: Locale,
    cx: &mut Context<MarkdownWorkspace>,
) -> impl IntoElement + use<> {
    let copy_src_tip = locale.text("copy");
    let copied_msg = locale.text("copied_notice").to_string();
    div()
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
        .child(Icon::default().path("icons/copy.svg").size(px(14.)))
}

/// 标题栏上的「编辑源码 / 完成」
pub(super) fn card_edit_btn(
    block_id: u64,
    is_editing: bool,
    pal: Palette,
    locale: Locale,
    cx: &mut Context<MarkdownWorkspace>,
) -> impl IntoElement + use<> {
    let edit_tip = if is_editing {
        locale.text("done_edit")
    } else {
        locale.text("edit_mermaid")
    };
    // 只放图标，文字放进悬停提示，标题栏右侧更紧凑
    div()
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
        )
}

impl MarkdownWorkspace {
    /// 卡片标题栏下面的源码编辑区
    pub(super) fn card_source_editor(&self, block_id: u64, pal: Palette, cx: &Context<Self>) -> AnyElement {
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
                    text_field::editor(&self.mermaid_input)
                        .h(px(rows as f32 * LINE_H + FRAME_PAD))
                        .font(theme::mono_font())
                        .text_size(px(14.))
                        .line_height(px(LINE_H)),
                ),
            ("mmd-edit-anim", block_id),
            motion::PopoverDirection::Down(8.0),
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::workspace::editor_view) fn render_mermaid_card(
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
        let MermaidFigure { el: diagram_el, drawn: has_diagram, playable, rendering: is_rendering } =
            self.mermaid_figure(block_id, code, pal, dark, locale, scale, avail_w, grow, cx);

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
                this.viewer_opened_from(block_id);
            }))
        });

        // 时序图：在放大查看的浮层里逐步播放
        let play_btn = playable.then(|| {
            diagram_icon_btn(("mmd-play", block_id), "icons/play.svg", true, locale.text("playback_open"), pal)
                .on_click(cx.listener(move |this, _, window, cx| this.open_diagram_player(block_id, window, cx)))
        });
        // 放映到这里时要不要逐步播放，记在源码的 `%% play` 里
        let in_slides = playable && mermaid_engine::plays_in_slides(code);
        let slides_btn = playable.then(|| {
            let tip = if in_slides { locale.text("playback_in_slides_on") } else { locale.text("playback_in_slides") };
            // 开着时用强调色，鼠标移上去也看得出来
            let pal = if in_slides { Palette { text: pal.accent, text_muted: pal.accent, hover_bg: pal.active_bg, ..pal } } else { pal };
            diagram_icon_btn(("mmd-slides", block_id), "icons/presentation.svg", true, tip, pal)
                .when(in_slides, |btn| btn.bg(pal.active_bg))
                .on_click(cx.listener(move |this, _, window, cx| this.toggle_plays_in_slides(block_id, window, cx)))
        });
        // 单独导出成能逐步播放的网页
        let playback_btn = playable.then(|| {
            let source = code.to_string();
            diagram_icon_btn(("mmd-playback", block_id), "icons/monitor-play.svg", true, locale.text("playback_export"), pal)
                .on_click(cx.listener(move |this, _, window, cx| this.export_playback(source.clone(), window, cx)))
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
                        // 后台按 SVG 原尺寸高倍光栅化，不受卡片 760px 宽度限制
                        this.copy_mermaid_image_to_clipboard(code_for_img_copy.clone(), dark, window, cx);
                    }))
            })
            .child(Icon::default().path("icons/image.svg").size(px(14.)));

        let copy_src_btn = card_copy_btn(block_id, code_for_copy, pal, locale, cx);

        let edit_btn = card_edit_btn(block_id, is_editing, pal, locale, cx);

        let brand_icon: AnyElement = match lang::lookup("mermaid") {
            Some(spec) => crate::workspace::overlays::slash_menu::render_lang_icon(spec, 15.0, dark),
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
            .children(play_btn)
            .children(slides_btn)
            .children(playback_btn)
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
        let extra_top = is_editing.then(|| self.card_source_editor(block_id, pal, cx));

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

    /// 图表本身，不带卡片：还没画好时是提示文字，源码有错时是错误信息
    #[allow(clippy::too_many_arguments)]
    pub(super) fn mermaid_figure(
        &self,
        block_id: u64,
        code: &str,
        pal: Palette,
        dark: bool,
        locale: Locale,
        scale: f32,
        avail_w: f32,
        grow: f32,
        cx: &mut Context<Self>,
    ) -> MermaidFigure {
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
        let playable = matches!(&mermaid_status, MermaidStatus::Ready(d) if d.playable);
        let el: AnyElement = match mermaid_status {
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
        MermaidFigure { el, drawn: has_diagram, playable, rendering: is_rendering }
    }

    /// 把 `code` 放进卡片的源码编辑区并聚焦。Mermaid 和轮播图共用一个编辑器，按块的语言高亮
    pub(in crate::workspace) fn open_card_source(&mut self, block_id: u64, code: String, window: &mut Window, cx: &mut Context<Self>) {
        let carousel = self.doc.blocks.iter().any(|b| b.id() == block_id && b.is_carousel());
        let (lang, hint) = if carousel {
            ("markdown", "![](a.png)\n<!-- slide -->\n![](b.png)")
        } else {
            ("mermaid", "flowchart LR\n  A --> B")
        };
        self.editing_mermaid_id = Some(block_id);
        self.with_sync_suppressed(|this| {
            this.mermaid_input.update(cx, |s, cx| {
                s.set_highlighter(lang, cx);
                s.set_placeholder(hint, window, cx);
                s.set_value(code, window, cx);
                s.focus(window, cx);
            });
        });
    }

    /// 开关「放映时逐步播放」：只在源码里加上或去掉 `%% play` 一行，可以撤销
    fn toggle_plays_in_slides(&mut self, block_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = self.doc.blocks.iter().find(|b| b.id() == block_id).and_then(|b| match b {
            RichBlock::CodeBlock { code, .. } => Some(code.clone()),
            _ => None,
        }) else {
            return;
        };
        let new = mermaid_engine::set_plays_in_slides(&old, !mermaid_engine::plays_in_slides(&old));
        self.doc.push_undo();
        if let Some(RichBlock::CodeBlock { code, .. }) = self.doc.blocks.iter_mut().find(|b| b.id() == block_id) {
            code.clone_from(&new);
            self.doc.dirty = true;
        }
        if self.editing_mermaid_id == Some(block_id) {
            self.with_sync_suppressed(|this| this.mermaid_input.update(cx, |s, cx| s.set_value(new, window, cx)));
        }
        cx.notify();
    }

    /// 打开或收起 Mermaid、轮播图卡片的源码编辑区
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
            self.open_card_source(block_id, code, window, cx);
            self.trigger_flow_expand(idx + 1, Some(48.0), cx);
        }
        cx.notify();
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
    pub(in crate::workspace::editor_view) fn render_math_block_card(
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
                let tex_len = tex.len();
                match status {
                    MathStatus::Ready(math) if !is_cursor_in_this => {
                        rendered = math_figure(&math)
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
                                    .child(math_figure(&math)),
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
            let size = if transitional { ((label.size * k) * 2.0).round().max(1.0) / 2.0 } else { label.size };
            paint_label(label, (ox, oy), k, LabelStyle { size, opacity: 1.0, bold: false }, window, cx);
        }
    });
}

pub(in crate::workspace) struct LabelStyle {
    /// 显示的字号
    pub(in crate::workspace) size: f32,
    pub(in crate::workspace) opacity: f32,
    pub(in crate::workspace) bold: bool,
}

/// 画图里的一行文字：`origin` 是图的左上角，`k` 是图的显示倍率
pub(in crate::workspace) fn paint_label(
    label: &DiagramLabel,
    origin: (f32, f32),
    k: f32,
    style: LabelStyle,
    window: &mut Window,
    cx: &mut App,
) {
    let mut font = gpui_kit::font(label.family.clone());
    font.weight = if style.bold { FontWeight::BOLD } else { FontWeight(f32::from(label.weight)) };
    if label.italic {
        font.style = FontStyle::Italic;
    }
    let run = TextRun {
        len: label.text.len(),
        font,
        color: Hsla::from(rgba(label.rgba)).opacity(style.opacity),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window.text_system().shape_line(label.text.clone(), px(style.size), &[run], None);
    let line_w = f32::from(shaped.width);
    let shift = match label.anchor {
        LabelAnchor::Start => 0.0,
        LabelAnchor::Middle => line_w / 2.0,
        LabelAnchor::End => line_w,
    };
    let top = px(origin.1 + label.baseline * k) - shaped.ascent;
    let line_h = shaped.ascent + shaped.descent;
    let _ = shaped.paint(point(px(origin.0 + label.x * k - shift), top), line_h, TextAlign::Left, None, window, cx);
}
