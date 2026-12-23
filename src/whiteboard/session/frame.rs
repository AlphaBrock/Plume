//! 双层合成绘制：静态底图层加紧贴脏矩形的活动层，停下来之后再把底图补清晰；还有画布上的鼠标指针。

use std::collections::hash_map::DefaultHasher;

use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{Bounds, Context, CursorStyle, Pixels, RenderImage, Task, point, px, size};
use image::{Frame, RgbaImage};
use tiny_skia::Pixmap;

use crate::media::image_cache;
use crate::whiteboard::core::model::{
    Color, Element, Handle, Kind, Rect, SELECTION_PADDING, Vec2, handles_beside, vec2,
};
use crate::whiteboard::core::layout;
use crate::whiteboard::interaction::editor::{Hover, Tool};
use crate::whiteboard::render::cursor::ToolCursor;
use crate::whiteboard::render::{Camera, Renderer, View, decode_photo, footprint, measure};
use crate::whiteboard::platform;

use super::{FrameLayers, LaserPoint, WhiteboardSession, laser_strokes};

const ERASE_FADE: f32 = 0.25;

/// 缩放停下来多久后把图片和字重画清楚
const SHARPEN_DELAY: Duration = Duration::from_millis(120);
/// 重画之前分几次备好清楚的字：每次最多花多久，两次之间让出多久
const SHARPEN_SLICE: Duration = Duration::from_millis(6);
const SHARPEN_PAUSE: Duration = Duration::from_millis(4);

/// 把激光笔轨迹画到位图上：每一笔单独连线，越旧越细，过了 `LASER_LIFE` 的点调用方先删掉
fn draw_laser_trail(renderer: &Renderer, target: &mut Pixmap, points: &[LaserPoint], view: &View, now: Instant) {
    for stroke in laser_strokes(points, now) {
        renderer.draw_laser(target, &stroke, view);
    }
}

/// tiny-skia 画好的透明位图交给 GPUI 显示：tiny-skia 是预乘 BGRA，GPUI `RenderImage` 采样要非预乘 BGRA，
/// 原地反预乘，半透明边缘才不发暗
fn overlay_render_image(pixmap: Pixmap) -> Option<Arc<RenderImage>> {
    let (width, height) = (pixmap.width(), pixmap.height());
    let mut raw = pixmap.take();
    for pixel in raw.as_chunks_mut::<4>().0 {
        let a = pixel[3];
        if a > 0 && a < 255 {
            let a32 = u32::from(a);
            pixel[0] = ((u32::from(pixel[0]) * 255 + a32 / 2) / a32).min(255) as u8;
            pixel[1] = ((u32::from(pixel[1]) * 255 + a32 / 2) / a32).min(255) as u8;
            pixel[2] = ((u32::from(pixel[2]) * 255 + a32 / 2) / a32).min(255) as u8;
        }
    }
    let img = RgbaImage::from_raw(width, height, raw)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(img)])))
}

fn expand_rect(slot: &mut Option<Rect>, r: Rect) {
    *slot = Some(match *slot {
        Some(existing) => existing.union(r),
        None => r,
    });
}

fn scene_rect_to_screen(r: Rect, cam: Camera) -> Rect {
    let tl = cam.to_screen(vec2(r.x, r.y));
    let br = cam.to_screen(vec2(r.x + r.w, r.y + r.h));
    Rect {
        x: tl.x.min(br.x),
        y: tl.y.min(br.y),
        w: (br.x - tl.x).abs(),
        h: (br.y - tl.y).abs(),
    }
}

fn scene_pt_to_screen_rect(p: Vec2, cam: Camera, pad_px: f32) -> Rect {
    let s = cam.to_screen(p);
    Rect {
        x: s.x - pad_px,
        y: s.y - pad_px,
        w: pad_px * 2.,
        h: pad_px * 2.,
    }
}

impl WhiteboardSession {
    // ---- 双层合成绘制（底图层 + 脏矩形活动层） ----

    /// 等缩放停稳，在后台解码不够大的照片，再一小段一小段地备好清楚的字，然后重画。
    pub(super) fn sharpen_later(scale: f32, dark: bool, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHARPEN_DELAY).await;
            let Ok((view, photos)) = this.update(cx, |this, _| {
                let view = View { camera: this.editor.camera, scale, dark, bgra: true };
                let area = ((this.size.x * scale).round() as u32, (this.size.y * scale).round() as u32);
                (view, this.renderer.photos_to_decode(&this.editor.elements, &view, area))
            }) else {
                return;
            };
            // 一张一张来，不同时占着好几张原图的内存
            for (picture, shown) in photos {
                let source = picture.clone();
                let pixmap = cx.background_executor().spawn(async move { decode_photo(&source, &view) }).await;
                if this.update(cx, |this, _| this.renderer.put_photo(&picture, pixmap, shown, &view)).is_err() {
                    return;
                }
            }
            let mut next = Some(0);
            while let Some(from) = next {
                let Ok(rest) = this.update(cx, |this, _| {
                    let view = View { camera: this.editor.camera, scale, dark, bgra: true };
                    let area = ((this.size.x * scale).round() as u32, (this.size.y * scale).round() as u32);
                    this.renderer.prepare_texts(&this.editor.elements, from, &view, area, SHARPEN_SLICE)
                }) else {
                    return;
                };
                next = rest;
                if next.is_some() {
                    cx.background_executor().timer(SHARPEN_PAUSE).await;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.sharp_ready = true;
                cx.notify();
            });
        })
    }

    pub(super) fn frame(
        &mut self,
        bounds: Bounds<Pixels>,
        scale: f32,
        dark: bool,
        accent: Color,
        canvas_bg: Color,
    ) -> Option<FrameLayers> {
        self.origin = vec2(f32::from(bounds.origin.x), f32::from(bounds.origin.y));
        self.size = vec2(f32::from(bounds.size.width), f32::from(bounds.size.height));
        if !self.initial_fit_done && self.size.x > 64. && self.size.y > 64. {
            self.initial_fit_done = true;
            if !self.editor.elements.is_empty() {
                self.editor.fit(self.size);
            }
        }
        let marks = self.find_marks();
        let caret_key = self
            .editor
            .editing_text()
            .map(|(content, edit)| (edit.id.clone(), edit.cursor, edit.anchor, content.len()));
        if caret_key != self.caret_key {
            self.caret_key = caret_key;
            self.caret_since = Instant::now();
        }
        let caret_shown = self.caret_shown();
        let width = (self.size.x * scale).round().max(1.) as u32;
        let height = (self.size.y * scale).round().max(1.) as u32;
        let editor = &self.editor;
        let view = View {
            camera: editor.camera,
            scale,
            dark,
            bgra: true,
        };
        let font_epoch = platform::hand_font_epoch();
        let active = editor.active();
        let zooming = self.last_zoom.replace(view.camera.zoom).is_some_and(|zoom| zoom != view.camera.zoom);
        if zooming {
            self.sharp_ready = false;
        }
        // 停下来到备好清楚的字之前也先用拉伸的，不然鼠标一动就会提前重画全部的字
        let hurry = zooming || (self.base_stretched && !self.sharp_ready);
        self.renderer.begin_frame(hurry);
        self.renderer.defer_photos = true;

        // 1. 底图层：仅包含非活动元素，拖动/选框/光标闪烁/激光笔均不触发底图重绘与上传
        let mut base_hasher = DefaultHasher::new();
        (width, height, dark, canvas_bg, scale.to_bits(), font_epoch).hash(&mut base_hasher);
        for value in [view.camera.scroll.x, view.camera.scroll.y, view.camera.zoom] {
            value.to_bits().hash(&mut base_hasher);
        }
        for element in editor.elements.iter().filter(|el| !active.contains(el.id.as_str())) {
            element.hash_all(&mut base_hasher);
        }
        let base_key = base_hasher.finish();

        let base_image = if let Some((cached, img)) = &self.base_layer
            && *cached == base_key
            && (hurry || !self.base_stretched)
        {
            img.clone()
        } else {
            let mut pixmap = Pixmap::new(width, height)?;
            view.clear_color(&mut pixmap, canvas_bg);
            for element in editor.elements.iter().filter(|el| !active.contains(el.id.as_str())) {
                self.renderer.draw(&mut pixmap, element, &view, 1.);
            }
            self.renderer.trim(&editor.elements);
            self.base_stretched = self.renderer.stretched;
            if self.base_stretched && !hurry {
                // 平移进来的照片不够大：再备一次
                self.sharp_ready = false;
                self.sharpen = None;
            }
            let img = RgbaImage::from_raw(width, height, pixmap.take())?;
            let img = Arc::new(RenderImage::new(vec![Frame::new(img)]));
            if let Some((_, old)) = self.base_layer.replace((base_key, img.clone())) {
                image_cache::queue_drop_image(old);
            }
            img
        };
        if !self.base_stretched || zooming {
            // 不缺清楚的字了，或者又开始缩放，之前备的不算
            self.sharpen = None;
        }
        // 活动层只有正在改的几个元素，直接画清楚；导出预览也用同一个 renderer
        self.renderer.hurry = false;
        self.renderer.defer_photos = false;

        // 2. 活动层：收集本帧需叠加绘制的动态内容并计算紧贴脏矩形
        let has_active = !active.is_empty();
        let show_selection = editor.selects() && editor.editing.is_none() && !editor.selected.is_empty();
        let text_sel = editor.text_selection();
        let caret = editor.caret().filter(|_| caret_shown);
        let has_overlay = has_active
            || !marks.is_empty()
            || show_selection
            || editor.marquee().is_some()
            || editor.lasso().is_some()
            || editor.snap.is_some()
            || text_sel.is_some()
            || caret.is_some()
            || !self.laser.is_empty();

        if !has_overlay {
            if let Some((_, _, old)) = self.overlay_layer.take() {
                image_cache::queue_drop_image(old);
            }
            return Some(FrameLayers {
                base: base_image,
                overlay: None,
            });
        }

        let mut ov_hasher = DefaultHasher::new();
        (
            width,
            height,
            dark,
            scale.to_bits(),
            font_epoch,
            accent,
            f32::from(bounds.origin.x).to_bits(),
            f32::from(bounds.origin.y).to_bits(),
        )
            .hash(&mut ov_hasher);
        for value in [view.camera.scroll.x, view.camera.scroll.y, view.camera.zoom] {
            value.to_bits().hash(&mut ov_hasher);
        }
        for element in editor.elements.iter().filter(|el| active.contains(el.id.as_str())) {
            element.hash_all(&mut ov_hasher);
        }
        editor.selected.hash(&mut ov_hasher);
        // 选中框/手柄与查找高亮都画在活动层：它们所依附元素的几何（方向键微移、撤销、改描边等不经拖拽的修改）
        // 也必须进入缓存键，否则底图已更新而活动层仍复用旧位置的选中框
        show_selection.hash(&mut ov_hasher);
        if show_selection {
            let (loose, groups) = editor.selection_outlines();
            for element in &loose {
                element.hash_all(&mut ov_hasher);
            }
            for area in groups.iter().chain(editor.selection_frame().as_ref()) {
                for v in [area.x, area.y, area.w, area.h] {
                    v.to_bits().hash(&mut ov_hasher);
                }
            }
        }
        for (id, quads, current) in &marks {
            id.hash(&mut ov_hasher);
            current.hash(&mut ov_hasher);
            if let Some(el) = editor.element(id) {
                el.hash_all(&mut ov_hasher);
            }
            for corner in quads.iter().flatten() {
                (corner.x.to_bits(), corner.y.to_bits()).hash(&mut ov_hasher);
            }
        }
        editor.erasing().hash(&mut ov_hasher);
        editor.marquee().is_some().hash(&mut ov_hasher);
        if let Some(m) = editor.marquee() {
            for v in [m.x, m.y, m.w, m.h] {
                v.to_bits().hash(&mut ov_hasher);
            }
        }
        if let Some(lasso) = editor.lasso() {
            lasso.len().hash(&mut ov_hasher);
            for pt in lasso {
                (pt.x.to_bits(), pt.y.to_bits()).hash(&mut ov_hasher);
            }
        } else {
            0usize.hash(&mut ov_hasher);
        }
        if let Some(snap) = &editor.snap {
            true.hash(&mut ov_hasher);
            snap.target.hash(&mut ov_hasher);
            if let Some(p) = snap.point {
                (p.x.to_bits(), p.y.to_bits()).hash(&mut ov_hasher);
            }
            if let Some((a, b)) = snap.guide {
                (a.x.to_bits(), a.y.to_bits(), b.x.to_bits(), b.y.to_bits()).hash(&mut ov_hasher);
            }
        } else {
            false.hash(&mut ov_hasher);
        }
        self.caret_key.hash(&mut ov_hasher);
        caret_shown.hash(&mut ov_hasher);
        self.laser.len().hash(&mut ov_hasher);
        marks.len().hash(&mut ov_hasher);
        self.find.open.hash(&mut ov_hasher);
        if self.find.open {
            self.find.query.hash(&mut ov_hasher);
            self.find.current.hash(&mut ov_hasher);
        }
        match self.hover {
            Hover::Nothing => 0u8.hash(&mut ov_hasher),
            Hover::Element => 1u8.hash(&mut ov_hasher),
            Hover::Handle(handle, _) => {
                2u8.hash(&mut ov_hasher);
                handle.hash(&mut ov_hasher);
            }
        }
        let ov_key = ov_hasher.finish();

        if self.laser.is_empty()
            && let Some((cached, ov_bounds, img)) = &self.overlay_layer
            && *cached == ov_key
        {
            return Some(FrameLayers {
                base: base_image,
                overlay: Some((*ov_bounds, img.clone())),
            });
        }

        // 计算覆盖全部活动内容的屏幕逻辑脏矩形（预留足够外边距覆盖手柄/描边/光晕/箭头）
        let cam = view.camera;
        let mut dirty: Option<Rect> = None;
        for (id, quads, _) in &marks {
            if let Some(el) = editor.element(id) {
                expand_rect(&mut dirty, scene_rect_to_screen(footprint(el), cam).expanded(8.));
            }
            for quad in quads {
                for corner in quad {
                    expand_rect(&mut dirty, scene_pt_to_screen_rect(*corner, cam, 8.));
                }
            }
        }
        for element in editor.elements.iter().filter(|el| active.contains(el.id.as_str())) {
            expand_rect(&mut dirty, scene_rect_to_screen(footprint(element), cam).expanded(24.));
        }
        let mut single_sel = false;
        let mut loose_sel: Vec<&Element> = Vec::new();
        let mut group_sel: Vec<Rect> = Vec::new();
        if show_selection {
            single_sel = editor.selected.len() == 1;
            let (loose, groups) = editor.selection_outlines();
            for element in &loose {
                expand_rect(
                    &mut dirty,
                    scene_rect_to_screen(element.aabb(), cam).expanded(SELECTION_PADDING + 18.),
                );
                if single_sel {
                    let label = (element.kind.is_linear() && !element.text.is_empty()).then(|| {
                        layout::label_box(element, &layout::layout(element, measure), measure)
                    });
                    for (_, pos) in handles_beside(element, cam.zoom, label) {
                        expand_rect(&mut dirty, scene_pt_to_screen_rect(pos, cam, 18.));
                    }
                }
            }
            for area in &groups {
                expand_rect(
                    &mut dirty,
                    scene_rect_to_screen(*area, cam).expanded(SELECTION_PADDING + 10.),
                );
            }
            if !single_sel
                && let Some(area) = editor.selection_frame()
            {
                expand_rect(
                    &mut dirty,
                    scene_rect_to_screen(area, cam).expanded(SELECTION_PADDING + 10.),
                );
            }
            loose_sel = loose;
            group_sel = groups;
        }
        if let Some(area) = editor.marquee() {
            expand_rect(&mut dirty, scene_rect_to_screen(area, cam).expanded(6.));
        }
        if let Some(outline) = editor.lasso() {
            for pt in outline {
                expand_rect(&mut dirty, scene_pt_to_screen_rect(*pt, cam, 8.));
            }
        }
        if let Some(snap) = &editor.snap {
            if let Some(target) = snap.target.as_deref().and_then(|id| editor.element(id)) {
                expand_rect(&mut dirty, scene_rect_to_screen(target.aabb(), cam).expanded(18.));
            }
            if let Some(pt) = snap.point {
                expand_rect(&mut dirty, scene_pt_to_screen_rect(pt, cam, 14.));
            }
            if let Some((from, to)) = snap.guide {
                expand_rect(&mut dirty, scene_pt_to_screen_rect(from, cam, 6.));
                expand_rect(&mut dirty, scene_pt_to_screen_rect(to, cam, 6.));
            }
        }
        if let Some((_, quads)) = &text_sel {
            for quad in quads {
                for corner in quad {
                    expand_rect(&mut dirty, scene_pt_to_screen_rect(*corner, cam, 8.));
                }
            }
        }
        if let Some((top, bottom, _)) = caret {
            expand_rect(&mut dirty, scene_pt_to_screen_rect(top, cam, 8.));
            expand_rect(&mut dirty, scene_pt_to_screen_rect(bottom, cam, 8.));
        }
        for pt in &self.laser {
            expand_rect(&mut dirty, scene_pt_to_screen_rect(pt.at, cam, 14.));
        }

        let Some(dirty) = dirty else {
            if let Some((_, _, old)) = self.overlay_layer.take() {
                image_cache::queue_drop_image(old);
            }
            return Some(FrameLayers {
                base: base_image,
                overlay: None,
            });
        };

        let px_x0 = (dirty.x * scale).floor().clamp(0., width as f32) as u32;
        let px_y0 = (dirty.y * scale).floor().clamp(0., height as f32) as u32;
        let px_x1 = ((dirty.x + dirty.w) * scale).ceil().clamp(0., width as f32) as u32;
        let px_y1 = ((dirty.y + dirty.h) * scale).ceil().clamp(0., height as f32) as u32;
        if px_x1 <= px_x0 || px_y1 <= px_y0 {
            if let Some((_, _, old)) = self.overlay_layer.take() {
                image_cache::queue_drop_image(old);
            }
            return Some(FrameLayers {
                base: base_image,
                overlay: None,
            });
        }

        let ov_w = px_x1 - px_x0;
        let ov_h = px_y1 - px_y0;
        let off_x = px_x0 as f32 / scale;
        let off_y = px_y0 as f32 / scale;
        let ov_bounds = Bounds::new(
            point(bounds.origin.x + px(off_x), bounds.origin.y + px(off_y)),
            size(px(ov_w as f32 / scale), px(ov_h as f32 / scale)),
        );
        let ov_view = View {
            camera: Camera {
                scroll: cam.scroll - vec2(off_x, off_y) * (1. / cam.zoom),
                zoom: cam.zoom,
            },
            scale,
            dark,
            bgra: true,
        };

        let mut ov = Pixmap::new(ov_w, ov_h)?;
        for (id, quads, current) in &marks {
            if let Some(element) = editor.element(id) {
                self.renderer
                    .draw_highlights(&mut ov, element, quads, &ov_view, *current);
            }
        }
        let erasing = editor.erasing();
        for element in editor.elements.iter().filter(|el| active.contains(el.id.as_str())) {
            let fade = if erasing.contains(&element.id) { ERASE_FADE } else { 1. };
            self.renderer.draw(&mut ov, element, &ov_view, fade);
        }
        if show_selection {
            let hovered = match self.hover {
                Hover::Handle(handle, _) => Some(handle),
                _ => None,
            };
            for element in &loose_sel {
                self.renderer
                    .draw_selection(&mut ov, element, &ov_view, accent, single_sel, hovered);
            }
            if loose_sel.len() + group_sel.len() > 1 {
                for area in &group_sel {
                    self.renderer.draw_frame(
                        &mut ov,
                        area.expanded(SELECTION_PADDING / ov_view.camera.zoom),
                        &ov_view,
                        accent,
                        false,
                    );
                }
            }
            if let (false, Some(area)) = (single_sel, editor.selection_frame()) {
                let area = area.expanded(SELECTION_PADDING / ov_view.camera.zoom);
                self.renderer.draw_frame(&mut ov, area, &ov_view, accent, false);
            }
        }
        if let Some(area) = editor.marquee() {
            self.renderer.draw_frame(&mut ov, area, &ov_view, accent, true);
        }
        if let Some(outline) = editor.lasso() {
            self.renderer.draw_lasso(&mut ov, outline, &ov_view, accent);
        }
        if let Some(snap) = &editor.snap {
            if let Some(target) = snap.target.as_deref().and_then(|id| editor.element(id)) {
                self.renderer
                    .draw_anchors(&mut ov, target, snap.point, &ov_view, accent);
            }
            if let Some((from, to)) = snap.guide {
                self.renderer.draw_guide(&mut ov, from, to, &ov_view, accent);
            }
        }
        if let Some((element, quads)) = &text_sel {
            self.renderer.draw_text_selection(&mut ov, element, quads, &ov_view);
        }
        if let Some((top, bottom, color)) = caret {
            self.renderer.draw_caret(&mut ov, top, bottom, &ov_view, color);
        }
        if !self.laser.is_empty() {
            draw_laser_trail(&self.renderer, &mut ov, &self.laser, &ov_view, Instant::now());
        }

        let ov_img = overlay_render_image(ov)?;
        if let Some((_, _, old)) = self.overlay_layer.replace((ov_key, ov_bounds, ov_img.clone())) {
            image_cache::queue_drop_image(old);
        }

        Some(FrameLayers {
            base: base_image,
            overlay: Some((ov_bounds, ov_img)),
        })
    }

    pub(super) fn tool_cursor(&self) -> Option<ToolCursor> {
        if self.cursor() != CursorStyle::Crosshair {
            return None;
        }
        match self.editor.tool {
            Tool::Create(Kind::Draw) => Some(ToolCursor::Pencil),
            Tool::Bucket => Some(ToolCursor::Bucket),
            Tool::Laser => Some(ToolCursor::Laser),
            Tool::Eraser => Some(ToolCursor::Eraser),
            _ => None,
        }
    }

    pub(super) fn cursor(&self) -> CursorStyle {
        if self.editor.is_panning() {
            return CursorStyle::ClosedHand;
        }
        if self.editor.space || self.editor.tool == Tool::Hand {
            return CursorStyle::OpenHand;
        }
        if self.over_text || self.editor.selecting_text() {
            return CursorStyle::IBeam;
        }
        match (self.editor.tool, self.hover) {
            (Tool::Create(Kind::Text), _) => CursorStyle::IBeam,
            (Tool::Create(_) | Tool::Eraser | Tool::Bucket | Tool::Laser, _) => {
                CursorStyle::Crosshair
            }
            (Tool::Lasso, Hover::Nothing) => CursorStyle::Crosshair,
            (_, Hover::Handle(Handle::Resize(horizontal, vertical), angle)) => {
                let direction = (vertical as f32).atan2(horizontal as f32) + angle;
                match (direction / std::f32::consts::FRAC_PI_4).round().rem_euclid(4.) as u8 {
                    0 => CursorStyle::ResizeLeftRight,
                    1 => CursorStyle::ResizeUpLeftDownRight,
                    2 => CursorStyle::ResizeUpDown,
                    _ => CursorStyle::ResizeUpRightDownLeft,
                }
            }
            (_, Hover::Handle(Handle::Segment(_, true), _)) => CursorStyle::ResizeUpDown,
            (_, Hover::Handle(Handle::Segment(_, false), _)) => CursorStyle::ResizeLeftRight,
            (_, Hover::Handle(..)) => CursorStyle::PointingHand,
            (_, Hover::Element) => CursorStyle::OpenHand,
            _ => CursorStyle::Arrow,
        }
    }
}
