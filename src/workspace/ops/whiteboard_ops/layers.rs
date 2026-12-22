//! 白板编辑层的绘制：进场、退场和载入中的过渡层。

use gpui_kit::component::button::Button;
use gpui_kit::component::{Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Styled, Window, div, px,
};

use crate::media::image_cache;
use crate::whiteboard::session::WhiteboardSession;
use crate::ui::motion::SPRING_LEAVE;
use crate::ui::theme;
use crate::workspace::MarkdownWorkspace;

use super::LoadingWhiteboard;

/// 进场时编辑层从下方这么远弹上来（只平移不改尺寸：画布按尺寸缓存位图，改尺寸会每帧重画）
const WB_SLIDE_PX: f32 = 22.0;

impl MarkdownWorkspace {
    pub(super) fn drop_leaving_whiteboard(&mut self, window: &mut Window) {
        if let Some(leaving) = self.whiteboard_leaving.take() {
            drop(leaving.session);
            image_cache::drain_dropped_images(window);
            // D3D 的纹理要过几次呈现才真正归还，补画几帧（与图片查看器共用计数）
            self.image_viewer_flush_frames = 8;
            window.request_animation_frame();
        }
    }

    /// 编辑层（含正在淡出的旧层）：铺在编辑区卡片上，按进度淡入并从下方滑上来
    pub(in crate::workspace) fn render_whiteboard_layers(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut layers = Vec::new();
        if let Some(leaving) = &mut self.whiteboard_leaving {
            leaving.fade.on_frame_render();
        }
        if let Some(leaving) = &self.whiteboard_leaving
            && (self.show_home || !leaving.fade.is_moving())
        {
            self.drop_leaving_whiteboard(window);
        }
        if let Some(leaving) = &self.whiteboard_leaving {
            window.request_animation_frame();
            // 退场层只剩画面：盖一层吃掉鼠标，不会再触发会话里的任何操作
            let cover = div()
                .id("whiteboard-leaving-cover")
                .absolute()
                .inset_0()
                .occlude();
            layers.push(self.whiteboard_layer(
                "whiteboard-session-leaving",
                leaving.session.clone(),
                leaving.fade.value(),
                false,
                Some(cover.into_any_element()),
                cx,
            ));
        }
        let mut handoff_loading = false;
        if let Some(active) = self.whiteboard_editor.as_mut() {
            if !active.started {
                // 首帧（整张光栅化）可能要几百毫秒：画完之前保持透明，画完再起跳，动画完整可见
                if active.session.read(cx).first_frame_ready() {
                    active.started = true;
                    active.open.animate_to(1.0);
                    handoff_loading = active.from_loading;
                }
                window.request_animation_frame();
            } else {
                if active.from_loading
                    && self.whiteboard_loading.as_ref().is_some_and(|l| !l.closing)
                {
                    handoff_loading = true;
                }
                active.open.on_frame_render();
                if active.open.is_moving() {
                    window.request_animation_frame();
                }
            }
        }
        if handoff_loading
            && let Some(loading) = self.whiteboard_loading.as_mut()
            && !loading.closing
        {
            loading.closing = true;
            if cx.reduce_motion() {
                loading.open.jump(0.0);
            } else {
                loading.open.animate_to_with(0.0, SPRING_LEAVE);
            }
        }
        if let Some(loading) = &self.whiteboard_loading
            && (self.show_home || (loading.closing && !loading.open.is_moving()))
        {
            self.whiteboard_loading = None;
        }
        if let Some(loading) = &self.whiteboard_loading {
            if loading.open.is_moving() {
                window.request_animation_frame();
            }
            layers.push(self.whiteboard_loading_layer(loading, cx));
        }
        if let Some(active) = &self.whiteboard_editor {
            layers.push(self.whiteboard_layer(
                "whiteboard-session-layer",
                active.session.clone(),
                active.open.value(),
                active.from_loading,
                None,
                cx,
            ));
        }
        layers
    }

    fn whiteboard_loading_layer(
        &self,
        loading: &LoadingWhiteboard,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = theme::palette(cx);
        let locale = Self::locale(cx);
        let t = loading.open.value().clamp(-0.1, 1.1);
        let root = self.workspace_root_bounds.get();
        let area = if self.show_home {
            self.body_area_bounds.get()
        } else {
            self.editor_area_bounds.get()
        };
        let has_area = area.size.width > px(1.) && area.size.height > px(1.);
        let slide = if loading.closing {
            px(0.)
        } else {
            px(WB_SLIDE_PX * (1.0 - t))
        };
        let framed = !self.chrome_hidden() || self.show_home;
        let card = div()
            .id(("whiteboard-loading-layer", loading.seq))
            .absolute()
            .when(framed, |d| {
                d.rounded(px(theme::PANEL_RADIUS))
                    .border_1()
                    .border_color(pal.panel_border)
            })
            .overflow_hidden()
            .bg(pal.paper_bg)
            .opacity(t.clamp(0.0, 1.0))
            .when(!loading.closing, |d| {
                d.occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            })
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .items_center()
                    .gap(px(14.))
                    .px(px(28.))
                    .py(px(24.))
                    .rounded(px(14.))
                    .bg(pal.card_surface)
                    .border_1()
                    .border_color(pal.subtle_border)
                    .shadow(theme::card_shadow(cx))
                    .child(
                        gpui_kit::component::spinner::Spinner::new()
                            .icon(Icon::default().path("icons/loader-circle.svg"))
                            .with_size(gpui_kit::component::Size::Size(px(22.)))
                            .color(pal.accent)
                            .ease(gpui_kit::linear),
                    )
                    .child(
                        v_flex()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                div()
                                    .max_w(px(320.))
                                    .truncate()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text)
                                    .child(loading.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(pal.text_muted)
                                    .child(locale.text("wb_loading")),
                            ),
                    )
                    .when(!loading.closing, |d| {
                        d.child(
                            h_flex().pt(px(2.)).child(
                                Button::new(("wb-loading-cancel", loading.seq))
                                    .outline()
                                    .small()
                                    .label(locale.text("cancel"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.cancel_whiteboard_loading(cx);
                                        window.focus(&this.focus_handle, cx);
                                    })),
                            ),
                        )
                    }),
            );
        if has_area {
            card.left(area.origin.x - root.origin.x)
                .top(area.origin.y - root.origin.y + slide)
                .w(area.size.width)
                .h(area.size.height)
        } else {
            card.inset_0().mt(slide)
        }
        .into_any_element()
    }

    fn whiteboard_layer(
        &self,
        id: &'static str,
        session: Entity<WhiteboardSession>,
        t: f32,
        crossfade_only: bool,
        cover: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = theme::palette(cx);
        // 位移跟着弹簧走（冲过头时略高一点再落回），透明度只在 0..1 之间；
        // 从加载过渡层原地交接时只做平滑交叉淡入，不再重复上移
        let t = t.clamp(-0.1, 1.1);
        let root = self.workspace_root_bounds.get();
        // 文档页铺在编辑区上（侧栏收起时编辑卡片能占的区域）；主页上打开的白板草稿铺满主页内容区
        let area = if self.show_home { self.body_area_bounds.get() } else { self.editor_area_bounds.get() };
        let has_area = area.size.width > px(1.) && area.size.height > px(1.);
        let slide = if crossfade_only {
            px(0.)
        } else {
            px(WB_SLIDE_PX * (1.0 - t))
        };
        // 专注模式下编辑区铺满窗口、没有圆角边框，编辑层跟着一样
        let framed = !self.chrome_hidden() || self.show_home;
        let layer = div()
            .id(id)
            .absolute()
            .when(framed, |d| {
                d.rounded(px(theme::PANEL_RADIUS)).border_1().border_color(pal.panel_border)
            })
            .overflow_hidden()
            .occlude()
            .opacity(t.clamp(0.0, 1.0))
            .child(session)
            .children(cover);
        if has_area {
            layer
                .left(area.origin.x - root.origin.x)
                .top(area.origin.y - root.origin.y + slide)
                .w(area.size.width)
                .h(area.size.height)
        } else {
            layer.inset_0().mt(slide)
        }
        .into_any_element()
    }
}
