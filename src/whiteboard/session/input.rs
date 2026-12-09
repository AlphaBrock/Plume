//! 白板会话输入处理：鼠标、滚轮、捏合、触控手势、激光笔、键盘快捷键、剪贴板、拖放与导入导出。

use std::time::Instant;

use gpui_kit::{
    AppContext as _, ClipboardEntry, ClipboardItem, Context, ExternalPaths, KeyDownEvent,
    KeyUpEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathPromptOptions,
    PinchEvent, ScrollEvent, Window, px,
};

use crate::Shell;
use crate::ui::theme;
use crate::whiteboard::WbError;
use crate::whiteboard::codec::{export, file, svg_embed};
use crate::whiteboard::core::model::{Element, Kind, Vec2, vec2};
use crate::whiteboard::core::text_edit;
use crate::whiteboard::interaction::editor::{Button as PointerButton, MAX_ZOOM, MIN_ZOOM, Order, Tool};
use crate::whiteboard::interaction::touch::TouchGesture;
use crate::whiteboard::platform;
use crate::whiteboard::render::{Renderer, measure, picture};

use super::{
    BUTTON_ZOOM, LASER_LIFE, LASER_SPACING, LASER_TICK, LaserPoint, NUDGE, NUDGE_FAST,
    WHEEL_LINE, WHEEL_ZOOM, WhiteboardSession, to_modifiers,
};

impl WhiteboardSession {
    // ---- 指针、滚轮与手势事件 ----

    pub(super) fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.export_menu_open = false;
        window.focus(&self.focus, cx);
        let button = match event.button {
            MouseButton::Left => PointerButton::Left,
            MouseButton::Middle => PointerButton::Middle,
            _ => PointerButton::Other,
        };
        let position = self.local(event.position);
        if self.editor.tool == Tool::Laser && button == PointerButton::Left && !self.editor.space {
            self.laser_down = true;
            self.laser_point(position, true, cx);
        }
        self.editor
            .pointer_down(position, button, to_modifiers(&event.modifiers), event.click_count);
        self.after(cx);
    }

    pub(super) fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let position = self.local(event.position);
        self.mouse = position;
        if self.laser_down {
            self.laser_point(position, false, cx);
        }
        self.over_text = self.editor.over_text(position);
        let was_dragging = self.editor.is_dragging() || self.editor.placing_line();
        self.editor.pointer_move(position, to_modifiers(&event.modifiers));
        if was_dragging || self.laser_down {
            self.after(cx);
            return;
        }
        let hover = self.editor.hover(position);
        if hover != self.hover {
            self.hover = hover;
            cx.notify();
        }
    }

    pub(super) fn mouse_up(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.button == MouseButton::Left {
            self.laser_down = false;
        }
        self.editor.pointer_up();
        self.after(cx);
    }

    pub(super) fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(WHEEL_LINE));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if event.modifiers.control || event.modifiers.platform {
            let steps = dy / WHEEL_LINE;
            let factor = WHEEL_ZOOM.powf(steps);
            self.editor.zoom_to(
                (self.editor.camera.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM),
                self.local(event.position),
            );
        } else {
            self.editor.pan(vec2(dx, dy));
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn pinch(&mut self, event: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        let zoom = (self.editor.camera.zoom * (1. + event.delta)).clamp(MIN_ZOOM, MAX_ZOOM);
        self.editor.zoom_to(zoom, self.local(event.position));
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn touch_gesture(&mut self, gesture: TouchGesture, cx: &mut Context<Self>) {
        match gesture {
            TouchGesture::Begin | TouchGesture::End => {
                self.editor.cancel_drag();
                cx.notify();
            }
            TouchGesture::Move { pan, scale, center } => {
                let anchor = center - self.origin;
                self.editor.pan(pan);
                if (scale - 1.).abs() > 1e-4 {
                    let target = (self.editor.camera.zoom * scale).clamp(MIN_ZOOM, MAX_ZOOM);
                    self.editor.zoom_to(target, anchor);
                }
                cx.notify();
            }
        }
    }

    fn laser_point(&mut self, position: Vec2, start: bool, cx: &mut Context<Self>) {
        let at = self.editor.camera.to_scene(position);
        let spacing = LASER_SPACING / self.editor.camera.zoom;
        if !start && self.laser.last().is_some_and(|last| (last.at - at).length() < spacing) {
            return;
        }
        self.laser.push(LaserPoint {
            at,
            born: Instant::now(),
            start,
        });
        cx.notify();
        if self.laser_ticking {
            return;
        }
        self.laser_ticking = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LASER_TICK).await;
                let alive = this.update(cx, |this, cx| {
                    let now = Instant::now();
                    this.laser.retain(|p| now.duration_since(p.born) < LASER_LIFE);
                    cx.notify();
                    this.laser_ticking = this.laser_down || !this.laser.is_empty();
                    this.laser_ticking
                });
                if !alive.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    // ---- 键盘与剪贴板 ----

    pub(super) fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window) {
            if event.keystroke.key.as_str() == "escape" {
                self.find.open = false;
                window.focus(&self.focus, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        let shift = event.keystroke.modifiers.shift;

        if self.editor.editing.is_some() {
            match key {
                "escape" => {
                    self.editor.commit_text();
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "enter" if ctrl => {
                    self.editor.commit_text();
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "enter" => {
                    self.editor.insert_text("\n");
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "backspace" => {
                    if ctrl {
                        self.editor.delete_word_backward();
                    } else {
                        self.editor.delete_backward();
                    }
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "delete" => {
                    if ctrl {
                        self.editor.delete_word_forward();
                    } else {
                        self.editor.delete_forward();
                    }
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "left" => {
                    if ctrl {
                        self.editor.move_cursor(text_edit::previous_word, shift);
                    } else {
                        self.editor.move_horizontal(false, shift);
                    }
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "right" => {
                    if ctrl {
                        self.editor.move_cursor(text_edit::next_word, shift);
                    } else {
                        self.editor.move_horizontal(true, shift);
                    }
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "up" => {
                    self.editor.move_vertical(false, shift);
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "down" => {
                    self.editor.move_vertical(true, shift);
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "home" => {
                    self.editor.move_cursor(text_edit::line_start, shift);
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "end" => {
                    self.editor.move_cursor(text_edit::line_end, shift);
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "a" if ctrl => {
                    self.editor.select_all_text();
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "c" | "x" if ctrl => {
                    if let Some(text) = self.editor.selected_text() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        if key == "x" {
                            self.editor.insert_text("");
                        }
                    }
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                "v" if ctrl => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        self.editor.insert_text(&text);
                    }
                    cx.stop_propagation();
                    self.after(cx);
                    return;
                }
                _ => {
                    cx.stop_propagation();
                    return;
                }
            }
        }

        if key == "space" && !ctrl {
            self.editor.space = true;
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if ctrl {
            match key {
                "z" if shift => self.editor.redo(),
                "z" => self.editor.undo(),
                "y" => self.editor.redo(),
                "a" => self.editor.select_all(),
                "d" => self.editor.duplicate_selected(),
                "g" if shift => self.editor.ungroup_selected(),
                "g" => self.editor.group_selected(),
                "c" => {
                    if let Some(payload) = self.editor.copy() {
                        cx.write_to_clipboard(ClipboardItem::new_string(payload));
                    }
                }
                "x" => {
                    if let Some(payload) = self.editor.copy() {
                        cx.write_to_clipboard(ClipboardItem::new_string(payload));
                        self.editor.delete_selected();
                    }
                }
                "v" => self.paste_from_clipboard(cx),
                "f" => {
                    self.find.open = true;
                    let input = self.find_input.clone();
                    input.update(cx, |s, cx| s.focus(window, cx));
                }
                "0" => self.editor.zoom_to(1.0, self.center()),
                "=" | "+" => self.editor.zoom_to(
                    (self.editor.camera.zoom * BUTTON_ZOOM).clamp(MIN_ZOOM, MAX_ZOOM),
                    self.center(),
                ),
                "-" => self.editor.zoom_to(
                    (self.editor.camera.zoom / BUTTON_ZOOM).clamp(MIN_ZOOM, MAX_ZOOM),
                    self.center(),
                ),
                "[" => self.editor.reorder(Order::Back),
                "]" => self.editor.reorder(Order::Front),
                "s" => {
                    cx.stop_propagation();
                    self.finish_session(false, window, cx);
                    return;
                }
                _ => return,
            }
            cx.stop_propagation();
            self.after(cx);
            return;
        }

        match key {
            "escape" => {
                if self.export_menu_open {
                    self.export_menu_open = false;
                } else if self.find.open {
                    self.find.open = false;
                } else if self.editor.is_dragging()
                    || self.editor.tool != Tool::Select
                    || !self.editor.selected.is_empty()
                {
                    self.editor.escape();
                } else {
                    cx.stop_propagation();
                    self.finish_session(false, window, cx);
                    return;
                }
            }
            "delete" | "backspace" => self.editor.delete_selected(),
            "left" => self.editor.nudge(vec2(if shift { -NUDGE_FAST } else { -NUDGE }, 0.)),
            "right" => self.editor.nudge(vec2(if shift { NUDGE_FAST } else { NUDGE }, 0.)),
            "up" => self.editor.nudge(vec2(0., if shift { -NUDGE_FAST } else { -NUDGE })),
            "down" => self.editor.nudge(vec2(0., if shift { NUDGE_FAST } else { NUDGE })),
            "[" => self.editor.reorder(Order::Backward),
            "]" => self.editor.reorder(Order::Forward),
            "1" if shift => self.editor.fit(self.size),
            "1" | "v" => self.editor.set_tool(Tool::Select),
            "h" => self.editor.set_tool(Tool::Hand),
            "2" | "r" => self.editor.set_tool(Tool::Create(Kind::Rectangle)),
            "3" | "d" => self.editor.set_tool(Tool::Create(Kind::Diamond)),
            "4" | "o" => self.editor.set_tool(Tool::Create(Kind::Ellipse)),
            "5" | "a" => self.editor.set_tool(Tool::Create(Kind::Arrow)),
            "6" => self.editor.set_tool(Tool::Create(Kind::Line)),
            "7" | "p" => self.editor.set_tool(Tool::Create(Kind::Draw)),
            "8" | "t" => self.editor.set_tool(Tool::Create(Kind::Text)),
            "s" => self.editor.set_tool(Tool::Create(Kind::Sticky)),
            "f" => self.editor.set_tool(Tool::Create(Kind::Frame)),
            "0" | "e" => self.editor.set_tool(Tool::Eraser),
            "l" => self.editor.set_tool(Tool::Lasso),
            "b" => self.editor.set_tool(Tool::Bucket),
            "k" => self.editor.set_tool(Tool::Laser),
            _ => return,
        }
        cx.stop_propagation();
        self.after(cx);
    }

    pub(super) fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key.as_str() == "space" && self.editor.space {
            self.editor.space = false;
            cx.notify();
        }
    }

    fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        for entry in item.entries() {
            if let ClipboardEntry::Image(img) = entry
                && let Some((pic, nat)) = picture::from_bytes(img.bytes.clone())
            {
                self.editor.insert_picture(pic, nat, self.size);
                return;
            }
        }
        if let Some(text) = item.text() {
            self.editor.paste(&text);
        }
    }

    pub(super) fn on_drop_paths(&mut self, paths: &ExternalPaths, _: &mut Window, cx: &mut Context<Self>) {
        let locale = cx.global::<Shell>().locale;
        for path in paths.paths() {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext == "excalidraw" {
                if let Ok(text) = String::from_utf8(bytes)
                    && let Some(loaded) = file::load(&text)
                {
                    self.editor.replace_all(loaded.elements);
                    self.editor.fit(self.size);
                    self.after(cx);
                    return;
                }
            } else if ext == "svg"
                && let Some(scene) = svg_embed::extract_scene_json(&bytes)
                && let Some(loaded) = file::load(&scene)
            {
                self.editor.replace_all(loaded.elements);
                self.editor.fit(self.size);
                self.after(cx);
                return;
            } else if let Some((pic, nat)) = picture::from_bytes(bytes) {
                self.editor.insert_picture(pic, nat, self.size);
                self.after(cx);
            } else {
                self.notify_user(locale.text("wb_image_failed"), cx);
            }
        }
    }

    // ---- 导入 / 导出动作 ----

    pub(super) fn pick_insert_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = cx.global::<Shell>().locale;
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(locale.text("wb_image").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = dialog.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let bytes = cx
                .background_spawn(async move { std::fs::read(&path).ok() })
                .await;
            let _ = this.update(cx, |this, cx| {
                let locale = cx.global::<Shell>().locale;
                if let Some(bytes) = bytes
                    && let Some((pic, nat)) = picture::from_bytes(bytes)
                {
                    this.editor.insert_picture(pic, nat, this.size);
                    this.after(cx);
                } else {
                    this.notify_user(locale.text("wb_image_failed"), cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn import_excalidraw_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = cx.global::<Shell>().locale;
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(locale.text("wb_import_file").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = dialog.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let loaded = cx
                .background_spawn(async move {
                    let bytes = std::fs::read(&path).ok()?;
                    if let Some(scene) = svg_embed::extract_scene_json(&bytes) {
                        return file::load(&scene).map(|l| l.elements);
                    }
                    let text = String::from_utf8(bytes).ok()?;
                    file::load(&text).map(|l| l.elements)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let locale = cx.global::<Shell>().locale;
                if let Some(elements) = loaded {
                    this.editor.replace_all(elements);
                    this.editor.fit(this.size);
                    this.after(cx);
                } else {
                    this.notify_user(locale.text("wb_open_failed"), cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn copy_board_image(&mut self, cx: &mut Context<Self>) {
        let locale = cx.global::<Shell>().locale;
        if self.editor.elements.is_empty() {
            self.notify_user(locale.text("wb_empty_card"), cx);
            return;
        }
        let dark = theme::is_dark(cx);
        let elements = self.editor.elements.clone();
        cx.spawn(async move |this, cx| {
            let res: Result<(), WbError> = cx
                .background_spawn(async move {
                    let refs: Vec<&Element> = elements.iter().collect();
                    let mut renderer = Renderer::default();
                    let pixmap =
                        crate::whiteboard::render::export_toned(&mut renderer, &refs, 2.0, true, dark)
                            .ok_or(WbError::EmptyCanvas)?;
                    platform::copy_png(&pixmap)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let locale = cx.global::<Shell>().locale;
                match res {
                    Ok(()) => this.notify_user(locale.text("wb_image_copied"), cx),
                    Err(err) => this.notify_user(err.display(locale), cx),
                }
            });
        })
        .detach();
    }

    pub(super) fn export_board_file(&mut self, ext: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let suggested = format!("whiteboard-{}.{ext}", platform::timestamp());
        let start_dir = self.default_dir.clone();
        let elements = self.editor.elements.clone();
        let dialog = cx.prompt_for_new_path(&start_dir, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = dialog.await else {
                return;
            };
            let res: Result<(), WbError> = cx
                .background_spawn(async move {
                    match ext {
                        "png" => {
                            let refs: Vec<&Element> = elements.iter().collect();
                            let mut renderer = Renderer::default();
                            let pixmap = crate::whiteboard::render::export(&mut renderer, &refs, 2.0, true)
                                .ok_or(WbError::EmptyCanvas)?;
                            export::write_png(&raw_path, &pixmap).map_err(WbError::Io)
                        }
                        "excalidraw.svg" => {
                            let outline = platform::is_hand_font_installed();
                            let svg_str = svg_embed::export_excalidraw_svg(&elements, measure, true, outline)
                                .ok_or(WbError::EmptyCanvas)?;
                            let path = if raw_path.to_string_lossy().to_ascii_lowercase().ends_with(".svg") {
                                raw_path
                            } else {
                                export::with_extension(&raw_path, "excalidraw.svg")
                            };
                            std::fs::write(path, svg_str)?;
                            Ok(())
                        }
                        _ => {
                            let json = file::save(&elements, measure);
                            std::fs::write(export::with_extension(&raw_path, "excalidraw"), json)?;
                            Ok(())
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let locale = cx.global::<Shell>().locale;
                match res {
                    Ok(()) => this.notify_user(locale.text("wb_saved_file"), cx),
                    Err(e) => this.notify_user(e.display(locale), cx),
                }
            });
        })
        .detach();
    }

}
