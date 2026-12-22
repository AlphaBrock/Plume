//! 图片上的上传状态：上传中是模糊压暗的图加三个依次起伏的圆点，失败是右下角可点的标签。
//! 这一层排在正文之后，用正文本帧刚量好的位置，所以图片本身不用换，版面不会动，滚动时也不错位。

use std::collections::HashMap;
use std::ops::Range;
use std::time::{Duration, Instant};

use gpui_kit::base::text::editor_host::{Caret, LeafGeometry};
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip};
use gpui_kit::prelude::*;
use gpui_kit::{
    Animation, AnimationExt, AnyElement, AvailableSpace, Bounds, Context, ElementId, Entity, Hsla, MouseButton, ObjectFit, Pixels,
    canvas, div, img, point, px, rgb, rgba, size,
};

use crate::media::image_cache;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::ops::upload_ops::upload_reason;
use crate::workspace::substates::{ImageUpload, UploadPhase};
use crate::workspace::types::EditorViewMode;

/// 圆点起伏一轮
const DOTS_CYCLE: Duration = Duration::from_millis(1200);
/// 每动一下都要重画整个窗口：头几秒 15 帧看着顺，等得久了降下来省 CPU
const DOTS_FPS: f32 = 15.0;
const DOTS_SLOW_FPS: f32 = 8.0;
const DOTS_SLOW_AFTER: Duration = Duration::from_secs(5);
/// 宽或高小于这个数的图放不下任何东西，只变淡
const MIN_MARK: f32 = 32.0;
/// 放得下完整的圆点和「上传失败 · 重试」的最小宽高
const FULL_W: f32 = 190.0;
const FULL_H: f32 = 72.0;

/// 图片在窗口里的位置。`LeafGeometry` 只给左右边和是否命中，上下边用二分找
fn atom_rect(geom: &LeafGeometry, range: &Range<usize>) -> Option<Bounds<Pixels>> {
    let start = geom.position_for_caret(Caret::new(range.start));
    let end = geom.position_for_caret(Caret::upstream(range.end));
    if end.x <= start.x {
        return None;
    }
    let x = start.x + (end.x - start.x) / 2.0;
    let inside = |y: Pixels| geom.atom_at(point(x, y)).as_ref() == Some(range);
    let seed = [start.y, end.y].map(|y| y + px(0.5)).into_iter().find(|y| inside(*y))?;
    let edge = |outside: Pixels| {
        let (mut within, mut beyond) = (seed, outside);
        for _ in 0..16 {
            let mid = within + (beyond - within) / 2.0;
            if inside(mid) { within = mid } else { beyond = mid }
        }
        within
    };
    let all = geom.bounds();
    let (top, bottom) = (edge(all.top() - px(1.)), edge(all.bottom() + px(1.)));
    Some(Bounds::from_corners(point(start.x, top), point(end.x, bottom)))
}

/// 图片按比例缩进框里居中，和正文画图片的方式一致
///（边框先对齐到屏幕像素再算比例，少了这步会比图宽出一个像素）
fn contain(frame: Bounds<Pixels>, w: f32, h: f32, screen_scale: f32) -> Bounds<Pixels> {
    if w <= 0.0 || h <= 0.0 || screen_scale <= 0.0 {
        return frame;
    }
    let device = |v: Pixels| (f32::from(v) * screen_scale).round();
    let (left, top) = (device(frame.left()), device(frame.top()));
    let (fw, fh) = (device(frame.right()) - left, device(frame.bottom()) - top);
    let fit = (fw / w).min(fh / h);
    let (iw, ih) = ((w * fit).round(), (h * fit).round());
    let logical = |v: f32| px(v / screen_scale);
    let origin = point(logical(left + ((fw - iw) / 2.0).floor()), logical(top + ((fh - ih) / 2.0).floor()));
    Bounds::new(origin, size(logical(iw), logical(ih)))
}

/// 三个圆点在一轮里某一刻的抬起程度，`0..=1`
fn dot_lifts(t: f32) -> [f32; 3] {
    [0.0, 0.14, 0.28].map(|delay| {
        let phase = (t - delay).rem_euclid(1.0);
        if phase < 0.6 { (phase / 0.6 * std::f32::consts::PI).sin() } else { 0.0 }
    })
}

fn dots_pill(item: &ImageUpload, small: bool, reduce_motion: bool) -> AnyElement {
    let (dot, gap, pad_x, pad_y, rise) = if small { (4., 3., 6., 6., 2.5) } else { (8., 7., 13., 11., 5.) };
    let (w, h) = (dot * 3. + gap * 2. + pad_x * 2., dot + pad_y * 2.);
    let pill = div().relative().flex_none().w(px(w)).h(px(h)).rounded_full().bg(rgba(0x1214_188c));
    let place = move |d: gpui_kit::Div, i: usize, y: f32, alpha: f32| {
        d.child(
            div()
                .absolute()
                .left(px(pad_x + i as f32 * (dot + gap)))
                .top(px(pad_y - y))
                .size(px(dot))
                .rounded_full()
                .bg(Hsla::from(rgb(0xffffff)).opacity(alpha)),
        )
    };
    if reduce_motion {
        return (0..3).fold(pill, |d, i| place(d, i, 0., 0.85)).into_any_element();
    }
    let fps = if item.show_at.elapsed() < DOTS_SLOW_AFTER { DOTS_FPS } else { DOTS_SLOW_FPS };
    pill.with_animation(
        ("upload-dots", item.id),
        Animation::new(DOTS_CYCLE).repeat().with_max_fps(fps),
        move |d, t| {
            let lifts = dot_lifts(t);
            (0..3).fold(d, |d, i| place(d, i, lifts[i] * rise, 0.4 + 0.6 * lifts[i]))
        },
    )
    .into_any_element()
}

/// 上传中（含排队）和刚传完淡出的画面。`radius` 和原图的圆角一致
fn busy_cover(item: &ImageUpload, w: f32, h: f32, radius: f32, paper: Hsla, reduce_motion: bool) -> AnyElement {
    let done = item.phase == UploadPhase::Done;
    let cover = div()
        .relative()
        .w(px(w))
        .h(px(h))
        .rounded(px(radius))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .map(|d| match &item.thumb {
            Some(thumb) => d
                .when(item.translucent, |d| d.bg(paper.opacity(1.0)))
                .child(img(thumb.clone()).absolute().inset_0().size_full().rounded(px(radius)).object_fit(ObjectFit::Fill)),
            // 还没有模糊图（图没解码好）：先用纸色把图冲淡
            None => d.bg(paper.opacity(0.5)),
        })
        .when(!done && w >= MIN_MARK && h >= MIN_MARK, |d| {
            d.child(dots_pill(item, w < FULL_W || h < FULL_H, reduce_motion))
        });
    if reduce_motion {
        return cover.into_any_element();
    }
    let id = if done { "upload-out" } else { "upload-in" };
    cover
        .with_animation((id, item.id), Animation::new(motion::FADE_FAST), move |d, t| {
            d.opacity(if done { 1.0 - t } else { t })
        })
        .into_any_element()
}

fn failed_tag(ws: &Entity<MarkdownWorkspace>, item: &ImageUpload, w: f32, h: f32, locale: Locale) -> Option<AnyElement> {
    let UploadPhase::Failed(error) = &item.phase else {
        return None;
    };
    if w < MIN_MARK || h < MIN_MARK {
        return None;
    }
    let full = w >= FULL_W && h >= 44.0;
    let reason = upload_reason(locale, error);
    let tip = if full { reason } else { format!("{}\n{reason}", locale.text("upload_failed_tag")) };
    let (ws, url) = (ws.clone(), item.url.clone());
    let icon = |path: &'static str, color: u32| Icon::default().path(path).size(px(13.)).text_color(rgb(color));
    let tag = h_flex()
        .id(("upload-failed", item.id))
        .absolute()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .bg(rgba(0x1214_18c4))
        .hover(|s| s.bg(rgba(0x1214_18e6)))
        .text_size(px(12.5))
        .text_color(rgb(0xffffff))
        .cursor_pointer()
        .map(|d| {
            if full {
                d.right(px(8.))
                    .bottom(px(8.))
                    .h(px(26.))
                    .px(px(9.))
                    .gap(px(6.))
                    .child(icon("icons/triangle-alert.svg", 0xff8078))
                    .child(locale.text("upload_failed_tag"))
            } else {
                d.right(px(4.)).bottom(px(4.)).size(px(22.)).child(icon("icons/refresh-cw.svg", 0xffffff))
            }
        })
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        // 点标签不算点图片
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            let url = url.clone();
            ws.update(cx, |ws, cx| ws.upload_image(url, window, cx));
        });
    Some(div().relative().w(px(w)).h(px(h)).child(tag).into_any_element())
}

/// 画着的一处图片
struct Spot {
    /// 所在段落（或单元格）和其中第几张：同一张图出现好几处时各有自己的动画，换一帧也不变
    id: (u64, usize),
    url: String,
    rect: Bounds<Pixels>,
}

impl MarkdownWorkspace {
    /// 屏幕上画着的、`wanted` 要的图片
    fn upload_spots(&self, geoms: &HashMap<u64, LeafGeometry>, wanted: impl Fn(&str) -> bool) -> Vec<Spot> {
        let mut out = Vec::new();
        for (key, addr) in self.doc.ordered_leaves() {
            let (Some(geom), Some(text)) = (geoms.get(&key), self.doc.leaf_rich_text(addr)) else {
                continue;
            };
            for (ordinal, url) in (0..).map_while(|i| text.image_by_piece(i).map(|(_, url)| (i, url))) {
                if wanted(url)
                    && let Some(range) = text.image_display_range(ordinal)
                    && let Some(rect) = atom_rect(geom, &range)
                {
                    out.push(Spot { id: (key, ordinal), url: url.to_string(), rect });
                }
            }
        }
        out
    }

    /// 这张图现在是不是有一部分露在编辑区里
    pub(in crate::workspace) fn image_in_viewport(&self, item: &ImageUpload) -> bool {
        let view = self.scroll_handle.bounds();
        item.card_spot.get().is_some_and(|spot| spot.intersects(&view))
            || self
                .upload_spots(&self.view_cache.geometries.borrow(), |u| u == item.url)
                .iter()
                .any(|spot| spot.rect.intersects(&view))
    }

    /// HTML 卡片里一张图上的状态，盖满 `w`×`h`、圆角 `radius` 的图。`nth` 是这一块里的第几张
    pub(in crate::workspace) fn html_image_upload_mark(
        &self,
        url: &str,
        (block_id, nth): (u64, usize),
        (w, h, radius): (f32, f32, f32),
        pal: Palette,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let item = self.image_uploads.find(self.active_tab_id(), url)?;
        let (ws, id) = (cx.entity(), item.id);
        let probe = canvas(
            move |bounds, _, cx| {
                let Some(item) = ws.read(cx).image_uploads.get(id) else {
                    return;
                };
                item.card_spot.set(Some(bounds));
                if item.is_active() && item.thumb.is_none() && !item.thumb_requested.get() {
                    let ws = ws.clone();
                    cx.defer(move |cx| ws.update(cx, |ws, cx| ws.request_upload_thumbs(vec![id], cx)));
                }
            },
            |_, _, _, _| {},
        );
        let mark = (item.show_at <= Instant::now()).then(|| match item.phase {
            UploadPhase::Failed(_) => failed_tag(&cx.entity(), item, w, h, locale),
            _ => Some(busy_cover(item, w, h, radius, pal.paper_bg, cx.reduce_motion())),
        });
        let cover = div()
            .id(ElementId::from((ElementId::from(("html-upload-mark", block_id)), nth.to_string())))
            .absolute()
            .inset_0()
            .child(probe.absolute().inset_0())
            .children(mark.flatten());
        Some(cover.into_any_element())
    }

    pub(in crate::workspace) fn render_upload_layer(&self, pal: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        // HTML 卡片这一帧画到了才会再记上，滚出屏幕的不留旧位置
        self.image_uploads.iter().for_each(|u| u.card_spot.set(None));
        let tab_id = self.active_tab_id();
        if self.mode != EditorViewMode::Wysiwyg
            || !self.image_uploads.iter().any(|u| u.tab_id == tab_id)
            || self.block_motion_busy()
            || self.table_dragging()
        {
            return None;
        }
        let ws = cx.entity();
        let geometries = self.view_cache.geometries.clone();
        let layer = canvas(
            move |_, window, cx| {
                let (locale, reduce_motion, now) = (Self::locale(cx), cx.reduce_motion(), Instant::now());
                let mut need_thumb = Vec::new();
                let mut marks: Vec<(Bounds<Pixels>, AnyElement)> = Vec::new();
                let this = ws.read(cx);
                let view = this.scroll_handle.bounds();
                let shown = |url: &str| this.image_uploads.find(tab_id, url).filter(|u| u.show_at <= now);
                let spots = this.upload_spots(&geometries.borrow(), |u| shown(u).is_some());
                for Spot { id: (leaf, ordinal), url, rect: frame } in spots {
                    let Some(item) = shown(&url).filter(|_| frame.intersects(&view)) else {
                        continue;
                    };
                    let rect = image_cache::get_cached_image(&url, this.asset_base_dir().as_deref())
                        .map_or(frame, |img| contain(frame, img.logical_width, img.logical_height, window.scale_factor()));
                    let (w, h) = (f32::from(rect.size.width), f32::from(rect.size.height));
                    if item.is_active() && item.thumb.is_none() && !item.thumb_requested.get() {
                        need_thumb.push(item.id);
                    }
                    let mark = match item.phase {
                        UploadPhase::Failed(_) => failed_tag(&ws, item, w, h, locale),
                        _ => Some(busy_cover(item, w, h, 0.0, pal.paper_bg, reduce_motion)),
                    };
                    let id = ElementId::from((ElementId::from(("upload-mark", leaf)), ordinal.to_string()));
                    marks.extend(mark.map(|el| (rect, div().id(id).child(el).into_any_element())));
                }
                if !need_thumb.is_empty() {
                    let ws = ws.clone();
                    cx.defer(move |cx| ws.update(cx, |ws, cx| ws.request_upload_thumbs(need_thumb, cx)));
                }
                for (rect, el) in &mut marks {
                    el.prepaint_as_root(rect.origin, rect.size.map(AvailableSpace::Definite), window, cx);
                }
                marks
            },
            |_, mut marks, window, cx| marks.iter_mut().for_each(|(_, el)| el.paint(window, cx)),
        );
        Some(layer.absolute().size_0().into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dots_rise_one_after_another_and_rest_together() {
        let peak = |i: usize| {
            (0..100).map(|n| n as f32 / 100.0).max_by(|a, b| dot_lifts(*a)[i].total_cmp(&dot_lifts(*b)[i])).unwrap()
        };
        assert!(peak(0) < peak(1) && peak(1) < peak(2));
        assert!((0..100).all(|n| dot_lifts(n as f32 / 100.0).iter().all(|v| (0.0..=1.0).contains(v))));
        // 首尾相接，循环时不跳
        for (a, b) in dot_lifts(0.0).iter().zip(dot_lifts(0.9999)) {
            assert!((a - b).abs() < 0.01);
        }
        assert_eq!(dot_lifts(0.95), [0.0; 3]);
    }

    #[test]
    fn cover_sits_exactly_on_the_drawn_image() {
        let frame = Bounds::new(point(px(10.), px(20.)), size(px(200.), px(100.)));
        assert_eq!(contain(frame, 400., 200., 1.0), frame);
        let tall = contain(frame, 100., 100., 1.0);
        assert_eq!(tall, Bounds::new(point(px(60.), px(20.)), size(px(100.), px(100.))));
        assert_eq!(contain(frame, 0., 0., 1.0), frame);
        // 125% 缩放下高 396.45 个屏幕像素，图实际画成 880×396
        let frame = Bounds::new(point(px(378.4), px(227.2)), size(px(704.8), px(317.16)));
        let drawn = contain(frame, 800., 360., 1.25).map(|v| (f32::from(v) * 1.25).round());
        assert_eq!(drawn, Bounds::new(point(473., 284.), size(880., 396.)));
    }
}
