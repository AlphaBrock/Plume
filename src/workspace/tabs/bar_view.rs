//! 顶部多文档标签栏视图、拖拽排序预览与标签右键/列表下拉菜单。

use std::collections::HashMap;
use std::time::Instant;

use gpui_kit::{
    Anchor, App, Bounds, Context, Corners, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled, TestSupportExt, Window,
    canvas, div, fill, point, px, size, transparent_black,
};
use gpui_kit::component::{Icon, WindowExt, h_flex};
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;

use crate::platform;
use crate::storage::sidebar;
use crate::ui::theme::{self, Palette};
use crate::workspace::chrome::menu::{MenuEntry, menu_key, tool_cell, tool_tip};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{PANEL_HEADER_BTN_SIZE, PANEL_HEADER_HEIGHT};

/// 单轴帧步长限幅阻尼弹簧：大文档切换导致首帧耗时长时，按 `dt ≤ 1/30s` 限幅推进，
/// 杜绝指示条跳过大半段行程或视觉瞬移卡顿。
#[derive(Clone, Copy, Debug)]
struct LensAxis {
    pos: f32,
    vel: f32,
}

impl LensAxis {
    fn new(pos: f32) -> Self {
        Self { pos, vel: 0.0 }
    }

    fn step(&mut self, target: f32, dt: f32) -> bool {
        let omega = std::f32::consts::TAU / 0.25;
        let zeta = 0.72;
        let dt = dt.clamp(0.0, 1.0 / 30.0);
        // 二阶半隐式子步进，任意刷新率下稳定不发散
        let sub = dt * 0.5;
        for _ in 0..2 {
            let acc = -omega * omega * (self.pos - target) - 2.0 * zeta * omega * self.vel;
            self.vel += acc * sub;
            self.pos += self.vel * sub;
        }
        let settled = (self.pos - target).abs() < 0.15 && self.vel.abs() < 2.0;
        if settled {
            self.pos = target;
            self.vel = 0.0;
        }
        !settled
    }
}

/// 多文档标签栏滑动指示条几何与平滑弹簧状态（直接按实时 `tab_scroll.offset().x` 在 GPU 绘制，
/// 零布局重排、横滚零延迟贴合、切换大文件不跳帧）。
#[derive(Default)]
pub(in crate::workspace) struct TabLensMetrics {
    strip_viewport_left: f32,
    rects: HashMap<u64, (f32, f32)>,
    lens_x: Option<LensAxis>,
    lens_w: Option<LensAxis>,
    last_tick: Option<Instant>,
}

/// 拖动标签时跟着鼠标走的小卡片
pub(in crate::workspace) struct DraggedTab {
    pub ix: usize,
    pub title: String,
    pal: Palette,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::floating_panel(cx)
            .px(px(10.))
            .py(px(5.))
            .rounded(px(7.))
            .text_size(px(13.))
            .text_color(self.pal.text)
            .child(self.title.clone())
    }
}

impl MarkdownWorkspace {
    /// 编辑器卡片顶部的多文档标签栏（紧凑 35px 全高贴边标签）：
    /// - 顶栏底条按 `PANEL_RADIUS - 1`（15px）严格贴合编辑器卡片左右圆角，消除尖角
    /// - 未横向滚动时，首标签左/上完全贴边并以 `15px` 左上圆角与卡片外框无缝融合，标签全高铺满顶栏
    /// - 发生横向滚动时，左侧自动浮出 24px 返回箭头按钮（自身带 `15px` 左上圆角），将滚动裁剪边界推至圆角之外，
    ///   杜绝滚动或悬停非首标签时左顶角露尖角或出现双圆弧
    pub(in crate::workspace) fn render_tab_bar(
        &self,
        pal: Palette,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let locale = Self::locale(cx);
        let corner_r = px(theme::PANEL_RADIUS - 1.);
        let scroll_x = f32::from(self.tab_scroll.offset().x);
        let scrolled_left = scroll_x < -0.5;
        self.tab_scrolled_left.set(scrolled_left);
        self.tab_lens_metrics
            .borrow_mut()
            .rects
            .retain(|id, _| self.tabs.iter().any(|t| t.id == *id));
        let active_tab_id = self.tabs.get(self.active_tab).map(|t| t.id);
        let mut strip = h_flex()
            .id("doc-tab-strip")
            .size_full()
            .min_w_0()
            .items_stretch()
            .gap(px(1.))
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll)
            .on_scroll(cx.listener(|this, _, _, cx| {
                // 仅在左端回退按钮显隐状态翻转时重绘，避免横向滚动多标签时逐像素触发整窗重建
                let now_scrolled = f32::from(this.tab_scroll.offset().x) < -0.5;
                if this.tab_scrolled_left.replace(now_scrolled) != now_scrolled {
                    cx.notify();
                }
            }));
        for ix in 0..self.tabs.len() {
            let doc = self.tab_doc(ix);
            let tab = &self.tabs[ix];
            let id = tab.id;
            let flush_left_corner = ix == 0 && !scrolled_left;
            let active = ix == self.active_tab;
            let dirty = doc.dirty;
            let reviewing = self.tab_has_reviews(ix);
            let preview = tab.preview;
            let title = self.tab_title(ix, locale);
            let deleted = self.tab_file_deleted(ix);
            let full_path = doc.file_path.clone();
            let group = tab.group_id.clone();

            // 右侧小格子：未保存时是圆点、悬停变成 ×；已保存的当前标签一直显示 ×
            let close_btn = div()
                .id(("doc-tab-close", id))
                .relative()
                .flex_none()
                .size(px(17.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .hover(move |s| s.bg(pal.tab_hover_bg))
                .child(
                    div()
                        .flex()
                        .when(dirty || !active, |d| d.opacity(0.))
                        .group_hover(group.clone(), |s| s.opacity(1.))
                        .child(Icon::default().path("icons/x.svg").size(px(12.)).text_color(pal.text_muted)),
                )
                .when(dirty, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(5.5))
                            .left(px(5.5))
                            .size(px(6.))
                            .rounded(px(3.))
                            .bg(pal.text_muted)
                            .group_hover(group.clone(), |s| s.opacity(0.)),
                    )
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                        this.close_tab(ix, window, cx);
                    }
                }));

            let drag_title = title.clone();
            let el = h_flex()
                .id(("doc-tab", id))
                .group(group.clone())
                .relative()
                .flex_none()
                .h_full()
                .items_center()
                .gap(px(5.))
                .pl(if flush_left_corner { px(14.) } else { px(11.) })
                .pr(px(8.))
                // 首标签未滚动时左上圆角 15px 与卡片外框同心融合（不画多余左描边）；其余标签 8px 顶圆角 + 左描边
                .when(flush_left_corner, |d| d.rounded_tl(corner_r).rounded_tr(px(8.)))
                .when(!flush_left_corner, |d| d.rounded_t(px(8.)).border_l_1())
                .border_r_1()
                .text_size(px(12.5))
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(pal.tab_active_bg)
                        .border_color(pal.tab_active_border)
                        .text_color(pal.text)
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!active, |d| {
                    d.border_color(transparent_black())
                        .text_color(pal.text_muted)
                        .hover(move |s| s.bg(pal.tab_hover_bg).text_color(pal.text))
                })
                .when(preview, |d| d.italic())
                .child(
                    Icon::default()
                        .path("icons/file-text.svg")
                        .size(px(13.5))
                        .flex_shrink_0()
                        .text_color(if active { pal.accent } else { pal.text_dimmed }),
                )
                // 斜体的预览标签右边留一点，末尾字母的斜出部分不被截掉
                .child(
                    div()
                        .max_w(px(220.))
                        .pr(px(2.))
                        .truncate()
                        .when(deleted, |d| d.line_through())
                        .child(title),
                )
                // AI 改过、还没审阅
                .when(reviewing, |d| {
                    d.child(div().id(("doc-tab-review", id)).flex_none().size(px(6.)).rounded_full().bg(pal.accent).test_support())
                })
                .child(close_btn)
                // 记录每个标签相对滚动内容的 (left, width)，在同帧 prepaint 阶段即刻供底部 GPU 指示条消费
                .child({
                    let metrics = self.tab_lens_metrics.clone();
                    let tab_scroll = self.tab_scroll.clone();
                    canvas(
                        move |bounds, _, _| {
                            let cur_scroll_x = f32::from(tab_scroll.offset().x);
                            let mut m = metrics.borrow_mut();
                            let content_left =
                                f32::from(bounds.origin.x) - m.strip_viewport_left - cur_scroll_x;
                            let width = f32::from(bounds.size.width);
                            m.rects.insert(id, (content_left, width));
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                })
                .when_some(full_path, |d, path| {
                    d.tooltip(move |window, cx| {
                        let text: gpui_kit::SharedString = path.to_string_lossy().into_owned().into();
                        gpui_kit::component::tooltip::Tooltip::new(text).build(window, cx)
                    })
                })
                .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                    let Some(ix) = this.tabs.iter().position(|t| t.id == id) else {
                        return;
                    };
                    if ev.click_count() >= 2 {
                        this.pin_tab(ix, cx);
                    }
                    this.switch_tab(ix, window, cx);
                }))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                            this.close_tab(ix, window, cx);
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                            let entries = this.tab_menu(ix, cx);
                            this.open_context_menu(menu_key("doc-tab", id), ev.position, entries, cx);
                        }
                    }),
                )
                .on_drag(DraggedTab { ix, title: drag_title, pal }, |dragged, _, _, cx| {
                    let (ix, title, pal) = (dragged.ix, dragged.title.clone(), dragged.pal);
                    cx.new(move |_| DraggedTab { ix, title, pal })
                })
                .drag_over::<DraggedTab>(move |s, _, _, _| s.bg(pal.tab_hover_bg))
                .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                    if let Some(to) = this.tabs.iter().position(|t| t.id == id) {
                        this.move_tab(dragged.ix, to, cx);
                    }
                }));
            strip = strip.child(el);
        }

        // 标签栏右侧空白区：双击新建空白文档，右键支持新建与恢复已关闭标签
        let strip_blank = div()
            .id("doc-tab-strip-blank")
            .flex_1()
            .min_w(px(28.))
            .h_full()
            .on_click(cx.listener(|this, ev: &gpui_kit::ClickEvent, window, cx| {
                if ev.click_count() >= 2 {
                    this.new_file_immediate(window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                    let entries = this.tab_strip_blank_menu(cx);
                    this.open_context_menu(menu_key("doc-tab-blank", 0), ev.position, entries, cx);
                }),
            );
        strip = strip.child(strip_blank);

        // 横向滚动后左侧浮出回退按钮（自带 15px 左上圆角），同时自然挡住滚动区左裁剪边避免刺穿卡片圆角
        let left_scroll_btn = scrolled_left.then(|| {
            div()
                .id("doc-tab-scroll-left")
                .flex_none()
                .w(px(24.))
                .h_full()
                .rounded_tl(corner_r)
                .bg(pal.tab_strip_bg)
                .border_r_1()
                .border_color(pal.subtle_border)
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(pal.text_muted)
                .hover(move |s| s.bg(pal.tab_hover_bg).text_color(pal.text))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.tab_scroll.scroll_to_item(0);
                    cx.notify();
                }))
                .child(Icon::default().path("icons/chevron-left.svg").size(px(14.)))
        });

        let list_key = menu_key("doc-tab-list", 0);
        let list_open = self.app_menu_key() == Some(list_key);
        let list_btn = self.menu_trigger(
            list_key,
            tool_tip(
                tool_cell("doc-tab-list", pal, list_open)
                    .w(px(PANEL_HEADER_BTN_SIZE))
                    .h(px(PANEL_HEADER_BTN_SIZE))
                    .min_w(px(PANEL_HEADER_BTN_SIZE))
                    .rounded(px(6.))
                    .px_0()
                    .child(Icon::default().path("icons/chevron-down.svg").size(px(14.))),
                locale.text("tab_list_tip"),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                let entries = this.tab_list_menu(cx);
                this.toggle_trigger_menu(list_key, Anchor::TopRight, entries, cx);
            })),
        );

        let strip_metrics = self.tab_lens_metrics.clone();
        let lens_metrics = self.tab_lens_metrics.clone();
        let lens_scroll = self.tab_scroll.clone();
        let accent = pal.accent;
        // 底部蓝色 Traveling Lens 指示条：在 paint 阶段直接读取同帧实测标签坐标 + 实时横向滚动偏移，
        // 并按限幅阻尼弹簧（dt ≤ 1/30s）推进绘制 GPU 矩形，彻底消除大文件切换卡顿、横滚脱节与布局重排
        let tab_lens_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let Some(active_id) = active_tab_id else {
                    return;
                };
                let mut guard = lens_metrics.borrow_mut();
                let m = &mut *guard;
                let Some(&(target_x, target_w)) = m.rects.get(&active_id) else {
                    return;
                };
                let now = Instant::now();
                let raw_dt = m
                    .last_tick
                    .map_or(0.0, |prev| now.duration_since(prev).as_secs_f32());
                // 从静息态刚被点击唤醒时首帧给一个柔和起步步长（1/60s），避免瞬间跨步
                let dt = if raw_dt > 0.1 {
                    1.0 / 60.0
                } else {
                    raw_dt.min(1.0 / 30.0)
                };
                m.last_tick = Some(now);

                let reduce = cx.reduce_motion();
                let (cur_x, cur_w, moving) = match (m.lens_x.as_mut(), m.lens_w.as_mut()) {
                    (Some(lx), Some(lw)) => {
                        if reduce {
                            *lx = LensAxis::new(target_x);
                            *lw = LensAxis::new(target_w);
                            (target_x, target_w, false)
                        } else {
                            let mx = lx.step(target_x, dt);
                            let mw = lw.step(target_w, dt);
                            (lx.pos, lw.pos, mx || mw)
                        }
                    }
                    _ => {
                        m.lens_x = Some(LensAxis::new(target_x));
                        m.lens_w = Some(LensAxis::new(target_w));
                        (target_x, target_w, false)
                    }
                };
                drop(guard);

                if moving {
                    window.request_animation_frame();
                }

                let live_scroll_x = f32::from(lens_scroll.offset().x);
                let vp_left = f32::from(bounds.origin.x);
                let vp_right = f32::from(bounds.right());
                let raw_left = vp_left + cur_x + live_scroll_x;
                let raw_right = raw_left + cur_w.max(12.0);
                let clipped_left = raw_left.max(vp_left);
                let clipped_right = raw_right.min(vp_right);
                if clipped_right <= clipped_left + 0.5 {
                    return;
                }
                let bar_h = 2.5;
                let quad = Bounds::new(
                    point(px(clipped_left), bounds.bottom() - px(bar_h)),
                    size(px(clipped_right - clipped_left), px(bar_h)),
                );
                window.paint_quad(fill(quad, accent).corner_radii(Corners {
                    top_left: px(1.5),
                    top_right: px(1.5),
                    bottom_right: px(0.),
                    bottom_left: px(0.),
                }));
            },
        )
        .absolute()
        .inset_0();
        let strip_wrap = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, _| {
                        strip_metrics.borrow_mut().strip_viewport_left = f32::from(bounds.origin.x);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(strip)
            .child(tab_lens_canvas);

        h_flex()
            .w_full()
            .flex_none()
            // 顶部左右圆角严格贴合编辑器卡片内圆角（PANEL_RADIUS - 1 = 15px）；
            // 与侧边栏共用 PANEL_HEADER_HEIGHT（35px）和 1px 底部分隔线
            .h(px(PANEL_HEADER_HEIGHT))
            .pr(px(8.))
            .gap(px(4.))
            .items_center()
            .rounded_t(corner_r)
            .bg(pal.tab_strip_bg)
            .border_b_1()
            .border_color(pal.subtle_border)
            .when_some(left_scroll_btn, |d, btn| d.child(btn))
            .child(strip_wrap)
            .child(list_btn)
    }

    /// 标签栏空白处右键菜单
    fn tab_strip_blank_menu(&self, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let mut entries = vec![
            MenuEntry::item(locale.text("home_new_doc"), |this, window, cx| {
                this.new_file_immediate(window, cx);
            })
            .icon("icons/file-plus.svg", None),
        ];
        if !self.closed_tabs.is_empty() {
            entries.push(
                MenuEntry::item(locale.text("tab_reopen_closed"), |this, window, cx| {
                    this.reopen_closed_tab(window, cx);
                })
                .icon("icons/undo-2.svg", None),
            );
        }
        entries
    }

    /// 标签右键菜单（关闭、关闭其他、关闭右侧、关闭已保存、恢复已关闭、定位侧栏与路径复制）
    fn tab_menu(&self, ix: usize, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let id = self.tabs[ix].id;
        let path = self.tab_doc(ix).file_path.clone();
        let has_right = ix + 1 < self.tabs.len();
        let has_saved = (0..self.tabs.len()).any(|i| !self.tab_doc(i).dirty);
        let mut entries = vec![
            MenuEntry::item(locale.text("tab_close"), move |this, window, cx| {
                if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                    this.close_tab(ix, window, cx);
                }
            })
            .icon("icons/x.svg", None),
            MenuEntry::item(locale.text("tab_close_others"), move |this, window, cx| {
                this.close_other_tabs(id, window, cx);
            })
            .icon("icons/copy-x.svg", None)
            .disabled(self.tabs.len() < 2),
            MenuEntry::item(locale.text("tab_close_right"), move |this, window, cx| {
                this.close_tabs_to_right(id, window, cx);
            })
            .icon("icons/arrow-right-to-line.svg", None)
            .disabled(!has_right),
            MenuEntry::item(locale.text("tab_close_saved"), |this, window, cx| {
                this.close_saved_tabs(window, cx);
            })
            .icon("icons/copy-x.svg", None)
            .disabled(!has_saved),
        ];
        if !self.closed_tabs.is_empty() {
            entries.push(
                MenuEntry::item(locale.text("tab_reopen_closed"), |this, window, cx| {
                    this.reopen_closed_tab(window, cx);
                })
                .icon("icons/undo-2.svg", None),
            );
        }
        if self.tabs[ix].preview {
            entries.push(
                MenuEntry::item(locale.text("tab_keep_open"), move |this, _, cx| {
                    if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                        this.pin_tab(ix, cx);
                    }
                })
                .icon("icons/pin.svg", None),
            );
        }
        if let Some(path) = path {
            let p_copy = path.to_string_lossy().into_owned();
            let in_ws = self
                .folder_root
                .as_deref()
                .is_some_and(|r| sidebar::path_within(&path, r));
            let rel_copy = sidebar::relative_display_path(&path, self.folder_root.as_deref());
            entries.push(MenuEntry::separator());
            if in_ws {
                let p_sidebar = path.clone();
                entries.push(
                    MenuEntry::item(locale.text("tab_reveal_in_sidebar"), move |this, _, cx| {
                        this.locate_path_in_sidebar(&p_sidebar, cx);
                    })
                    .icon("icons/locate-fixed.svg", None),
                );
            }
            entries.push(
                MenuEntry::item(locale.text("tree_reveal"), move |_, _, _| platform::reveal_in_explorer(&path))
                    .icon("icons/external-link.svg", None),
            );
            entries.push(
                MenuEntry::item(locale.text("ctx_copy_path"), move |_, window, cx| {
                    Self::copy_with_notice(p_copy.clone(), window, cx);
                })
                .icon("icons/copy.svg", None),
            );
            if let Some(rel) = rel_copy {
                entries.push(
                    MenuEntry::item(locale.text("ctx_copy_rel_path"), move |_, window, cx| {
                        Self::copy_with_notice(rel.clone(), window, cx);
                    })
                    .icon("icons/copy.svg", None),
                );
            }
        }
        entries
    }

    /// 标签栏右端下拉：所有打开的文档
    fn tab_list_menu(&self, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        (0..self.tabs.len())
            .map(|ix| {
                let id = self.tabs[ix].id;
                let doc = self.tab_doc(ix);
                let mut title = self.tab_title(ix, locale);
                if doc.dirty {
                    title.push_str(" ●");
                }
                MenuEntry::item(title, move |this, window, cx| {
                    if let Some(ix) = this.tabs.iter().position(|t| t.id == id) {
                        this.switch_tab(ix, window, cx);
                    }
                })
                .icon("icons/file-text.svg", None)
                .checked(ix == self.active_tab)
            })
            .collect()
    }

    /// 批量关闭指定标签 id 列表（未保存的留着并汇总提示，由关闭其他/右侧/已保存复用）。
    fn close_tab_ids(&mut self, ids: Vec<u64>, window: &mut Window, cx: &mut Context<Self>) {
        let mut kept_dirty = 0usize;
        for id in ids {
            let Some(ix) = self.tabs.iter().position(|t| t.id == id) else {
                continue;
            };
            if self.tab_doc(ix).dirty {
                kept_dirty += 1;
                continue;
            }
            self.remove_tab(ix, window, cx);
        }
        if kept_dirty > 0 {
            let msg = Self::locale(cx).format("tab_kept_unsaved", "count", &kept_dirty);
            window.push_notification(Notification::info(msg), cx);
        }
    }

    /// 关闭其他标签：没保存的留着
    fn close_other_tabs(&mut self, keep_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.id == keep_id) {
            self.switch_tab(ix, window, cx);
        }
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id).filter(|&id| id != keep_id).collect();
        self.close_tab_ids(ids, window, cx);
    }

    /// 关闭指定标签右侧的所有已保存标签
    fn close_tabs_to_right(&mut self, anchor_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pos) = self.tabs.iter().position(|t| t.id == anchor_id) else {
            return;
        };
        let ids: Vec<u64> = self.tabs[pos + 1..].iter().map(|t| t.id).collect();
        self.close_tab_ids(ids, window, cx);
    }

    /// 关闭所有已保存标签（保留所有未保存修改）
    fn close_saved_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<u64> = (0..self.tabs.len())
            .filter(|&ix| !self.tab_doc(ix).dirty)
            .map(|ix| self.tabs[ix].id)
            .collect();
        self.close_tab_ids(ids, window, cx);
    }
}
