//! 白板会话输入处理：鼠标、滚轮、捏合、触控手势、激光笔、键盘快捷键、剪贴板、拖放与导入导出。

use std::time::Instant;

use gpui_kit::{
    AppContext as _, ClipboardEntry, ClipboardItem, Context, ExternalPaths, KeyDownEvent,
    KeyUpEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathPromptOptions,
    PinchEvent, ScrollEvent, Window, px,
};

use crate::Shell;
use crate::whiteboard::WbError;
use crate::whiteboard::codec::{export, file, svg_embed};
use crate::whiteboard::core::model::{Element, Kind, Vec2, vec2};
use crate::whiteboard::core::text_edit;
use crate::whiteboard::interaction::editor::{Button as PointerButton, Editor, MAX_ZOOM, MIN_ZOOM, Order, Tool};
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
        window.focus(&self.focus, cx);
        self.stop_glide();
        self.close_popovers();
        let button = match event.button {
            MouseButton::Left => PointerButton::Left,
            MouseButton::Middle => PointerButton::Middle,
            _ => PointerButton::Other,
        };
        let position = self.local(event.position);
        // 评论工具点在画布上是开一个输入框，不是画东西
        if self.editor.tool == Tool::Create(Kind::Comment) && button == PointerButton::Left && !self.editor.space {
            self.start_comment(position, window, cx);
            return;
        }
        self.settle_comments(cx);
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
        if self.pin_moved(position, cx) {
            return;
        }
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
            if self.pin_up(cx) {
                return;
            }
        }
        self.editor.pointer_up();
        self.after(cx);
    }

    pub(super) fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.stop_glide();
        let delta = event.delta.pixel_delta(px(WHEEL_LINE));
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        if event.modifiers.control || event.modifiers.platform {
            let steps = dy / WHEEL_LINE;
            let factor = WHEEL_ZOOM.powf(steps);
            self.editor.zoom_to(
                (self.editor.camera.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM),
                self.local(event.position),
            );
        } else if event.modifiers.shift {
            // Shift+滚轮横着平移
            self.editor.pan(vec2(dy, 0.));
        } else {
            self.editor.pan(vec2(dx, dy));
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn pinch(&mut self, event: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.stop_glide();
        let zoom = (self.editor.camera.zoom * (1. + event.delta)).clamp(MIN_ZOOM, MAX_ZOOM);
        self.editor.zoom_to(zoom, self.local(event.position));
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn touch_gesture(&mut self, gesture: TouchGesture, cx: &mut Context<Self>) {
        match gesture {
            TouchGesture::Begin | TouchGesture::End => {
                self.stop_glide();
                self.laser_down = false;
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
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let ctrl = keystroke.modifiers.control || keystroke.modifiers.platform;
        let shift = keystroke.modifiers.shift;
        // 导入 Mermaid 对话框是模态的：Esc 关掉，Ctrl+Enter 插入；其它按键不落到后面的画布上，
        // 但也不拦（拦了就不交给输入法），留给对话框里的输入框
        if self.mermaid_open() {
            if key == "escape" {
                self.close_mermaid();
                window.focus(&self.focus, cx);
                cx.notify();
                cx.stop_propagation();
            } else if ctrl && key == "enter" {
                self.insert_mermaid(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        // 导出对话框、色板、端点弹层先收起
        if key == "escape" && (self.export_open() || self.picker.is_some() || self.heads_picker.is_some()) {
            self.close_export();
            self.close_popovers();
            window.focus(&self.focus, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // 导出对话框是模态的：其它按键不落到后面的画布上
        if self.export_open() {
            cx.stop_propagation();
            return;
        }
        if self.comments.busy() && key == "escape" {
            self.close_comments(window, cx);
            cx.stop_propagation();
            return;
        }
        // 输入框里也能按 Ctrl+F；在查找栏里按 Esc 关掉它
        if ctrl && key == "f" {
            self.open_find(window, cx);
            cx.stop_propagation();
            window.prevent_default();
            return;
        }
        if self.find.open && key == "escape" && self.find_input_focused(window, cx) {
            self.close_find(window, cx);
            cx.stop_propagation();
            return;
        }
        // 焦点在输入框里时按键是在打字，不是快捷键；Esc 让焦点回到画布
        if !self.focus.is_focused(window) {
            if key == "escape" {
                window.focus(&self.focus, cx);
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if self.editor.editing.is_some() {
            // AltGr 在 Windows 上报成 Ctrl+Alt，那是在打字（波兰语的 ą、德语的 @），不是快捷键
            let command = ctrl && !keystroke.modifiers.alt;
            // 没处理的普通按键不能拦：拦了就不交给输入法，字打不进去
            if self.text_key(key, command, shift, cx) || command {
                cx.stop_propagation();
            }
            return;
        }
        if key == "space" && !ctrl {
            self.editor.space = true;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let step = if shift { NUDGE_FAST } else { NUDGE };
        let editor = &mut self.editor;
        match (ctrl, key) {
            (true, "z") if shift => editor.redo(),
            (true, "z") => editor.undo(),
            (true, "y") => editor.redo(),
            (true, "a") => editor.select_all(),
            (true, "d") => editor.duplicate_selected(),
            (true, "c") => {
                if let Some(payload) = editor.copy() {
                    cx.write_to_clipboard(ClipboardItem::new_string(payload));
                }
            }
            (true, "x") => {
                if let Some(payload) = editor.copy() {
                    cx.write_to_clipboard(ClipboardItem::new_string(payload));
                    editor.delete_selected();
                }
            }
            (true, "v") => self.paste_from_clipboard(cx),
            (true, "s") => {
                cx.stop_propagation();
                window.prevent_default();
                self.finish_session(false, window, cx);
                return;
            }
            (true, "o") => self.import_excalidraw_file(window, cx),
            (true, "e") if shift => self.open_export(window, cx),
            (true, "m") => self.open_mermaid(window, cx),
            (true, "g") if shift => editor.ungroup_selected(),
            (true, "g") => editor.group_selected(),
            (true, "0") => self.glide_change(cx, |editor, viewport| editor.zoom_to(1., viewport * 0.5)),
            (true, "=" | "+") => self.zoom_by(BUTTON_ZOOM, cx),
            (true, "-") => self.zoom_by(1. / BUTTON_ZOOM, cx),
            (true, "]") => editor.reorder(if shift { Order::Front } else { Order::Forward }),
            (true, "[") => editor.reorder(if shift { Order::Back } else { Order::Backward }),
            (true, _) => return,
            (false, "delete" | "backspace") => editor.delete_selected(),
            (false, "escape") => {
                if editor.is_dragging() || editor.tool != Tool::Select || !editor.selected.is_empty() {
                    editor.escape();
                } else {
                    // 什么都没选、没在操作时 Esc 完成并保存，回到文档
                    cx.stop_propagation();
                    self.finish_session(false, window, cx);
                    return;
                }
            }
            (false, "enter") if editor.placing_line() => editor.finish_line(),
            (false, "left") => editor.nudge(vec2(-step, 0.)),
            (false, "right") => editor.nudge(vec2(step, 0.)),
            (false, "up") => editor.nudge(vec2(0., -step)),
            (false, "down") => editor.nudge(vec2(0., step)),
            (false, "1" | "!") if shift => self.glide_change(cx, Editor::fit),
            (false, "v" | "1") => editor.set_tool(Tool::Select),
            (false, "h") => editor.set_tool(Tool::Hand),
            (false, "r" | "2") => editor.set_tool(Tool::Create(Kind::Rectangle)),
            (false, "d" | "3") => editor.set_tool(Tool::Create(Kind::Diamond)),
            (false, "o" | "4") => editor.set_tool(Tool::Create(Kind::Ellipse)),
            (false, "a" | "5") => editor.set_tool(Tool::Create(Kind::Arrow)),
            (false, "l" | "6") => editor.set_tool(Tool::Create(Kind::Line)),
            (false, "p" | "7") => editor.set_tool(Tool::Create(Kind::Draw)),
            (false, "t" | "8") => editor.set_tool(Tool::Create(Kind::Text)),
            (false, "n" | "9") => editor.set_tool(Tool::Create(Kind::Sticky)),
            (false, "f") => editor.set_tool(Tool::Create(Kind::Frame)),
            (false, "s") => editor.set_tool(Tool::Lasso),
            (false, "c") => editor.set_tool(Tool::Create(Kind::Comment)),
            (false, "b") => editor.set_tool(Tool::Bucket),
            (false, "k") => editor.set_tool(Tool::Laser),
            (false, "i") => self.pick_insert_image(window, cx),
            (false, "e" | "0") => editor.set_tool(Tool::Eraser),
            _ => return,
        }
        // 快捷键处理过了，不再交给输入法，否则按 T 选文字工具后会多打出一个 t
        cx.stop_propagation();
        window.prevent_default();
        self.after(cx);
    }

    /// 正在编辑文字时的按键。返回处理了没有：没处理的是在打字，要留给输入法。
    fn text_key(&mut self, key: &str, ctrl: bool, shift: bool, cx: &mut Context<Self>) -> bool {
        let editor = &mut self.editor;
        match (ctrl, key) {
            (true, key @ ("c" | "x")) => {
                let Some(selected) = editor.selected_text() else {
                    return true;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(selected));
                if key == "x" {
                    editor.delete_backward();
                }
            }
            (true, "v") => {
                if let Some(pasted) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    editor.insert_text(&pasted);
                }
            }
            _ if edit_text_key(editor, key, ctrl, shift) => {}
            _ => return false,
        }
        self.after(cx);
        true
    }

    pub(super) fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        self.glide_change(cx, |editor, viewport| editor.zoom_to(editor.camera.zoom * factor, viewport * 0.5));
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
                self.glide_change(cx, |editor, viewport| editor.insert_picture(pic, nat, viewport));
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
                    self.load_scene(loaded, cx);
                    return;
                }
            } else if matches!(ext.as_str(), "mmd" | "mermaid") {
                // 拖进来的 Mermaid 文件：转成图形加到现有内容里
                let read = String::from_utf8(bytes).is_ok_and(|text| self.insert_mermaid_text(&text, cx));
                if !read {
                    self.notify_user(locale.text("wb_open_failed"), cx);
                }
            } else if ext == "svg"
                && let Some(scene) = svg_embed::extract_scene_json(&bytes)
                && let Some(loaded) = file::load(&scene)
            {
                self.load_scene(loaded, cx);
                return;
            } else if let Some((pic, nat)) = picture::from_bytes(bytes) {
                self.glide_change(cx, |editor, viewport| editor.insert_picture(pic, nat, viewport));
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
                    this.glide_change(cx, |editor, viewport| editor.insert_picture(pic, nat, viewport));
                    this.after(cx);
                } else {
                    this.notify_user(locale.text("wb_image_failed"), cx);
                }
            });
        })
        .detach();
    }

    /// 打开的场景换掉整块画布；有认不出的元素时告诉用户丢了几个（原版如此）。
    /// 导入白板文件：画布还空着就整个载入、看全部；已经有东西（评论也算）时加到旁边的空地上，不换掉、不重叠。
    fn load_scene(&mut self, loaded: file::Loaded, cx: &mut Context<Self>) {
        let skipped = loaded.skipped;
        if self.editor.elements.is_empty() {
            self.editor.replace_all(loaded.elements);
            self.stop_glide();
            self.editor.fit(self.size);
        } else {
            self.glide_change(cx, |editor, viewport| editor.insert_in_view(loaded.elements, viewport));
        }
        self.after(cx);
        if skipped > 0 {
            let locale = cx.global::<Shell>().locale;
            self.notify_user(locale.format("wb_elements_skipped", "count", &skipped), cx);
        }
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
            // 白板文件加到画布上；读不出白板时当成 Mermaid（.mmd 之类），转成图形加到现有内容里
            let loaded = cx
                .background_spawn(async move {
                    let bytes = std::fs::read(&path).ok()?;
                    if let Some(scene) = svg_embed::extract_scene_json(&bytes) {
                        return file::load(&scene).map(Ok);
                    }
                    let text = String::from_utf8(bytes).ok()?;
                    Some(file::load(&text).ok_or(text))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let locale = cx.global::<Shell>().locale;
                match loaded {
                    Some(Ok(loaded)) => this.load_scene(loaded, cx),
                    Some(Err(text)) if this.insert_mermaid_text(&text, cx) => {}
                    _ => this.notify_user(locale.text("wb_open_failed"), cx),
                }
            });
        })
        .detach();
    }

    pub(super) fn copy_board_image(&mut self, scale: f32, background: bool, cx: &mut Context<Self>) {
        let locale = cx.global::<Shell>().locale;
        self.editor.commit_text();
        // 选中了东西时只导出选中的（连同整组），否则导出全部；评论不在图里
        let elements: Vec<Element> = self.editor.export_set().into_iter().cloned().collect();
        if elements.is_empty() {
            self.notify_user(locale.text("wb_empty_card"), cx);
            return;
        }
        // 和导出对话框的预览、PNG 一样按浅色画（原版如此）：贴到别处时颜色不随 Plume 主题变
        cx.spawn(async move |this, cx| {
            let res: Result<(), WbError> = cx
                .background_spawn(async move {
                    let refs: Vec<&Element> = elements.iter().collect();
                    let mut renderer = Renderer::default();
                    let pixmap = crate::whiteboard::render::export(&mut renderer, &refs, scale, background)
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

    pub(super) fn export_board_file(
        &mut self,
        ext: &'static str,
        scale: f32,
        background: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let suggested = format!("whiteboard-{}.{ext}", platform::timestamp());
        let start_dir = self.default_dir.clone();
        self.editor.commit_text();
        // 图片只导出选中的（没选时全部）；.excalidraw 文件保存整块白板（含评论）
        let elements: Vec<Element> = if ext == "excalidraw" {
            self.editor.elements.clone()
        } else {
            self.editor.export_set().into_iter().cloned().collect()
        };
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
                            let pixmap = crate::whiteboard::render::export(&mut renderer, &refs, scale, background)
                                .ok_or(WbError::EmptyCanvas)?;
                            export::write_png(&raw_path, &pixmap).map_err(WbError::Io)
                        }
                        "excalidraw.svg" => {
                            let outline = platform::is_hand_font_installed();
                            let svg_str = svg_embed::export_excalidraw_svg(&elements, measure, background, outline)
                                .ok_or(WbError::EmptyCanvas)?;
                            let path = if raw_path.to_string_lossy().to_ascii_lowercase().ends_with(".svg") {
                                raw_path
                            } else {
                                export::with_extension(&raw_path, "excalidraw.svg")
                            };
                            crate::storage::fileio::write_atomic(&path, svg_str.as_bytes())?;
                            Ok(())
                        }
                        _ => {
                            let json = file::save(&elements, measure);
                            crate::storage::fileio::write_atomic(&export::with_extension(&raw_path, "excalidraw"), json.as_bytes())?;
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

/// 编辑文字时不碰剪贴板的按键：移动光标、删除、换行、结束编辑。不是这些键时什么都不做，返回 `false`。
fn edit_text_key(editor: &mut Editor, key: &str, ctrl: bool, shift: bool) -> bool {
    // 画框名称只有一行
    let single_line = editor.editing_kind() == Some(Kind::Frame);
    match (ctrl, key) {
        (false, "escape") | (true, "enter") => editor.commit_text(),
        (false, "enter") if single_line => editor.commit_text(),
        (false, "enter") => editor.insert_text("\n"),
        (false, "backspace") => editor.delete_backward(),
        (true, "backspace") => editor.delete_word_backward(),
        (false, "delete") => editor.delete_forward(),
        (true, "delete") => editor.delete_word_forward(),
        (false, "left") => editor.move_horizontal(false, shift),
        (false, "right") => editor.move_horizontal(true, shift),
        (true, "left") => editor.move_cursor(text_edit::previous_word, shift),
        (true, "right") => editor.move_cursor(text_edit::next_word, shift),
        (_, "up") => editor.move_vertical(false, shift),
        (_, "down") => editor.move_vertical(true, shift),
        (false, "home") => editor.move_cursor(text_edit::line_start, shift),
        (false, "end") => editor.move_cursor(text_edit::line_end, shift),
        (true, "home") => editor.move_cursor(text_edit::text_start, shift),
        (true, "end") => editor.move_cursor(text_edit::text_end, shift),
        (true, "a") => editor.select_all_text(),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::interaction::editor::Modifiers;

    #[test]
    fn typing_keys_are_left_to_the_input_method() {
        let mut editor = Editor::new(measure, 42);
        editor.set_tool(Tool::Create(Kind::Text));
        editor.pointer_down(vec2(10., 10.), PointerButton::Left, Modifiers { shift: false }, 1);
        editor.pointer_up();
        editor.insert_text("ab");
        // 字母、数字、符号、空格，以及画布上当快捷键用的那些：都不处理，也不动文字
        for key in ["h", "v", "t", "a", "c", "x", "1", "-", "space", "/"] {
            assert!(!edit_text_key(&mut editor, key, false, false), "{key}");
            assert!(!edit_text_key(&mut editor, key, false, true), "shift {key}");
        }
        assert_eq!(editor.editing_text().unwrap().0, "ab");
        assert!(edit_text_key(&mut editor, "backspace", false, false));
        assert!(edit_text_key(&mut editor, "enter", false, false));
        assert_eq!(editor.editing_text().unwrap().0, "a\n");
        assert!(edit_text_key(&mut editor, "a", true, false));
        assert!(edit_text_key(&mut editor, "escape", false, false));
        assert!(editor.editing.is_none());
    }
}
