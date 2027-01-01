//! 白板会话输入处理：鼠标、滚轮、捏合、触控手势、激光笔、键盘快捷键、剪贴板、拖放与导入导出。

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui_kit::{
    AppContext as _, ClipboardEntry, ClipboardItem, Context, DispatchPhase, Entity, ExternalPaths, KeyDownEvent,
    KeyUpEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathPromptOptions,
    PinchEvent, ScrollEvent, Window, px,
};

use crate::Shell;
use crate::ui::overwrite::may_write_to;
use crate::whiteboard::WbError;
use crate::whiteboard::codec::{export, file, pdf, svg_embed};
use crate::whiteboard::core::model::{Element, Kind, Picture, Style, Vec2, vec2};
use crate::whiteboard::core::text_edit;
use crate::whiteboard::figure::paper::Page;
use crate::whiteboard::interaction::editor::{Arrange, Button as PointerButton, Editor, MAX_ZOOM, MIN_ZOOM, Order, Tool};
use crate::whiteboard::interaction::touch::TouchGesture;
use crate::whiteboard::mermaid;
use crate::whiteboard::platform;
use crate::whiteboard::render::{Renderer, measure, picture};

use super::export_ui::ExportOptions;
use super::{
    BUTTON_ZOOM, LASER_LIFE, LASER_SPACING, LaserPoint, NUDGE, NUDGE_FAST,
    WHEEL_LINE, WHEEL_ZOOM, WhiteboardSession, to_modifiers,
};

impl WhiteboardSession {
    // ---- 指针、滚轮与手势事件 ----

    pub(super) fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        window.focus(&self.focus, cx);
        if self.pressed.is_some_and(|held| held != event.button) {
            // 拖着的时候又按下另一个键：手上的事接着做
            return;
        }
        // 上次松手没收到（在窗口外松开、被别的窗口打断），先当作松了
        self.release(cx);
        self.pressed = Some(event.button);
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
        // 双击公式是改源码
        if event.click_count >= 2
            && button == PointerButton::Left
            && let Some(id) = self.editor.formula_at(position).map(|formula| formula.id.clone())
        {
            self.pressed = None;
            self.open_formula(Some(id), window, cx);
            return;
        }
        if self.editor.tool == Tool::Laser && button == PointerButton::Left && !self.editor.space {
            self.laser_down = true;
            self.laser_point(position, true, cx);
        }
        self.editor
            .pointer_down(position, button, to_modifiers(&event.modifiers), event.click_count);
        self.after(cx);
    }

    /// 没按着键时鼠标在画布上移动。按着键的时候由 [`Self::track_drag`] 接管。
    pub(super) fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.pressed.is_none() {
            self.pointer_moved(event, cx);
        }
    }

    /// 从画布上按下以后，鼠标移到工具栏、面板上面甚至窗口外面，拖动都照常跟着走、照常松手。
    /// 画布元素只收得到直接落在它上面的事件，所以按着键时改在窗口这一层接。
    pub(super) fn track_drag(entity: Entity<Self>, window: &mut Window) {
        let session = entity.downgrade();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let _ = session.update(cx, |this, cx| {
                if this.pressed.is_none() {
                    return;
                }
                if event.pressed_button.is_none() {
                    this.release(cx);
                }
                this.pointer_moved(event, cx);
            });
        });
        let session = entity.downgrade();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            let _ = session.update(cx, |this, cx| {
                if this.pressed == Some(event.button) {
                    this.release(cx);
                }
            });
        });
    }

    fn pointer_moved(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let position = self.local(event.position);
        self.mouse = position;
        if self.pin_moved(position, cx) {
            return;
        }
        self.aim_comment(position, cx);
        if self.laser_down {
            self.laser_point(position, false, cx);
        }
        let over_text = self.editor.over_text(position);
        let was_dragging = self.editor.is_dragging();
        let snap = self.editor.snap.clone();
        self.editor.pointer_move(position, to_modifiers(&event.modifiers));
        if was_dragging || self.laser_down {
            self.over_text = over_text;
            self.after(cx);
            return;
        }
        let hover = self.editor.hover(position);
        // 选着连线工具时，靠近形状会提示连到哪里
        if hover != self.hover || over_text != self.over_text || snap != self.editor.snap {
            self.hover = hover;
            self.over_text = over_text;
            cx.notify();
        }
    }

    /// 松开从画布上按下的那个键。
    fn release(&mut self, cx: &mut Context<Self>) {
        if self.pressed.take().is_none() {
            return;
        }
        self.laser_down = false;
        if self.pin_up(cx) {
            return;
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
                self.pressed = None;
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
    }

    /// 渲染开始时走一帧：删掉淡完的激光点，还有没淡完的就接着要下一帧
    pub(super) fn step_laser(&mut self, window: &mut Window) {
        if self.laser.is_empty() {
            return;
        }
        let now = Instant::now();
        self.laser.retain(|p| now.duration_since(p.born) < LASER_LIFE);
        if !self.laser.is_empty() {
            window.request_animation_frame();
        }
    }

    // ---- 键盘与剪贴板 ----

    pub(super) fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let ctrl = keystroke.modifiers.control || keystroke.modifiers.platform;
        // 上档字符（`!`、`}`）报上来时不带 Shift，要再看窗口记下的修饰键
        let shift = keystroke.modifiers.shift || window.modifiers().shift;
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
        // 公式对话框同样：Esc 关掉，Ctrl+Enter 插入或保存
        if self.formula_open() {
            if key == "escape" {
                self.dismiss_formula(window, cx);
                cx.stop_propagation();
            } else if ctrl && key == "enter" {
                self.accept_formula(window, cx);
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
        // 完成并保存：正在写字、焦点在查找栏或色号框里也一样
        if ctrl && !keystroke.modifiers.alt && key == "s" {
            cx.stop_propagation();
            window.prevent_default();
            self.finish_session(false, window, cx);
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
        // 带 Alt 的组合（包括 AltGr 打出来的符号）不是画布的快捷键
        if keystroke.modifiers.alt {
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
            (true, "c") if shift => editor.copy_style(),
            (true, "v") if shift && editor.can_paste_style() => editor.paste_style(),
            (true, "l") if shift => editor.toggle_lock(),
            (true, "left") if shift => editor.arrange(Arrange::Left),
            (true, "right") if shift => editor.arrange(Arrange::Right),
            (true, "up") if shift => editor.arrange(Arrange::Top),
            (true, "down") if shift => editor.arrange(Arrange::Bottom),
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
            (true, "o") => self.import_excalidraw_file(window, cx),
            (true, "e") if shift => self.open_export(window, cx),
            (true, "m") if shift => self.open_formula(None, window, cx),
            (true, "m") => self.open_mermaid(window, cx),
            (true, "g") if shift => editor.ungroup_selected(),
            (true, "g") => editor.group_selected(),
            (true, "0") => self.glide_change(cx, |editor, viewport| editor.zoom_to(1., viewport * 0.5)),
            (true, "=" | "+") => self.zoom_by(BUTTON_ZOOM, cx),
            (true, "-") => self.zoom_by(1. / BUTTON_ZOOM, cx),
            (true, "]" | "}") => editor.reorder(if shift { Order::Front } else { Order::Forward }),
            (true, "[" | "{") => editor.reorder(if shift { Order::Back } else { Order::Backward }),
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
            (false, "enter") => {
                let Some(id) = editor.selected_formula().map(|formula| formula.id.clone()) else {
                    return;
                };
                self.open_formula(Some(id), window, cx);
            }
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
            (false, "c") if shift => self.toggle_comment_pins(cx),
            (false, "c") => editor.set_tool(Tool::Create(Kind::Comment)),
            (false, "b") => editor.set_tool(Tool::Bucket),
            (false, "q") => editor.keep_tool = !editor.keep_tool,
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

    /// 切到别的窗口或输入框以后收不到松开空格的事件，不管的话画布一直停在平移状态。
    pub(super) fn keys_lost(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.editor.space) {
            cx.notify();
        }
    }

    fn paste_from_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        let image = item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::Image(image) if !image.bytes.is_empty() => Some(image.bytes.clone()),
            _ => None,
        });
        let text = item.text();
        if let Some(bytes) = image {
            self.import_in_background(cx, move |_| {
                let picture = match picture::from_bytes(bytes) {
                    Some((picture, size)) => Imported::Picture(picture, size),
                    None => text.map_or(Imported::BadPicture, Imported::Pasted),
                };
                vec![picture]
            });
        } else if let Some(text) = text {
            self.editor.paste(&text);
        }
    }

    /// 读文件、解码图片、排 Mermaid 都可能要好一会儿，放到后台做，读好了按原来的顺序加到画布上。
    fn import_in_background(&mut self, cx: &mut Context<Self>, read: impl FnOnce(Style) -> Vec<Imported> + Send + 'static) {
        let style = self.editor.style;
        let import = Arc::new(Import::default());
        self.importing.push(import.clone());
        cx.spawn(async move |this, cx| {
            let reading = import.clone();
            cx.background_spawn(async move { reading.finish(read(style)) }).await;
            let _ = this.update(cx, |this, cx| {
                // 会话收尾时已经等到并加上的，这里就没有了
                let Some(at) = this.importing.iter().position(|waiting| Arc::ptr_eq(waiting, &import)) else {
                    return;
                };
                this.importing.remove(at);
                this.add_batch(import.wait(Duration::ZERO), cx);
            });
        })
        .detach();
    }

    fn add_batch(&mut self, batch: Vec<Imported>, cx: &mut Context<Self>) {
        for item in batch {
            self.add_imported(item, cx);
        }
        self.after(cx);
    }

    /// 切标签、关窗时内容要马上写回文档：刚贴的图、刚拖进来的文件还没读完就等一等，不能丢下。
    pub(super) fn settle_imports(&mut self, cx: &mut Context<Self>) {
        let deadline = Instant::now() + IMPORT_PATIENCE;
        for import in std::mem::take(&mut self.importing) {
            self.add_batch(import.wait(deadline.saturating_duration_since(Instant::now())), cx);
        }
    }

    fn add_imported(&mut self, imported: Imported, cx: &mut Context<Self>) {
        let locale = cx.global::<Shell>().locale;
        match imported {
            Imported::Scene(loaded) => self.load_scene(loaded, cx),
            Imported::Elements(elements) => {
                self.glide_change(cx, |editor, viewport| _ = editor.insert_in_view(elements, viewport));
            }
            Imported::Picture(picture, size) => {
                self.glide_change(cx, |editor, viewport| editor.insert_picture(picture, size, viewport));
            }
            Imported::Pasted(text) => self.editor.paste(&text),
            Imported::BadPicture => self.notify_user(locale.text("wb_image_failed"), cx),
            Imported::BadFile => self.notify_user(locale.text("wb_open_failed"), cx),
        }
    }

    pub(super) fn on_drop_paths(&mut self, paths: &ExternalPaths, _: &mut Window, cx: &mut Context<Self>) {
        let paths = paths.paths().to_vec();
        self.import_in_background(cx, move |style| paths.iter().map(|path| Imported::read(path, style)).collect());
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
            let _ = this.update(cx, |this, cx| {
                this.import_in_background(cx, move |_| {
                    let picture = read_limited(&path).and_then(picture::from_bytes);
                    vec![picture.map_or(Imported::BadPicture, |(picture, size)| Imported::Picture(picture, size))]
                });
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
            self.glide_change(cx, |editor, viewport| _ = editor.insert_in_view(loaded.elements, viewport));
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
            let _ = this.update(cx, |this, cx| {
                this.import_in_background(cx, move |style| vec![Imported::read(&path, style)]);
            });
        })
        .detach();
    }

    pub(super) fn copy_board_image(&mut self, options: ExportOptions, cx: &mut Context<Self>) {
        let locale = cx.global::<Shell>().locale;
        self.editor.commit_text();
        // 选中了东西时只导出选中的（连同整组），否则导出全部；评论不在图里
        let elements: Vec<Element> = self.editor.export_set().into_iter().cloned().collect();
        let all = self.editor.elements.clone();
        if elements.is_empty() {
            self.notify_user(locale.text("wb_empty_card"), cx);
            return;
        }
        // 和导出对话框的预览、PNG 一样按浅色画（原版如此）：贴到别处时颜色不随 Plume 主题变
        cx.spawn(async move |this, cx| {
            let res: Result<(), WbError> = cx
                .background_spawn(async move {
                    let refs: Vec<&Element> = elements.iter().collect();
                    let page = Page::of(&refs, &all).ok_or(WbError::EmptyCanvas)?.with_width(options.print);
                    let pixmap = draw_page(&page, options)?;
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
        options: ExportOptions,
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
        // Plume 不认识、只负责带着走的内容也要写进导出的文件；只导出选中的时，别的元素不混进去
        let mut extras = self.extras.clone();
        if elements.len() < self.editor.elements.iter().filter(|element| element.kind != Kind::Comment).count() {
            extras.passthrough.clear();
            extras.passthrough_files.clear();
        }
        let all = self.editor.elements.clone();
        let dialog = cx.prompt_for_new_path(&start_dir, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = dialog.await else {
                return;
            };
            let path = export::with_extension(&raw_path, ext);
            if !may_write_to(&path, &raw_path, cx).await {
                return;
            }
            // 一般一眨眼就好；大图要等一会儿，先说一声正在导出
            let slow = cx.spawn({
                let this = this.clone();
                async move |cx| {
                    cx.background_executor().timer(EXPORT_PATIENCE).await;
                    let _ = this.update(cx, |this, cx| {
                        let locale = cx.global::<Shell>().locale;
                        this.notify_user(locale.text("wb_exporting"), cx);
                    });
                }
            });
            let res: Result<(), WbError> = cx
                .background_spawn(async move {
                    let refs: Vec<&Element> = elements.iter().collect();
                    let page = || Page::of(&refs, &all).ok_or(WbError::EmptyCanvas).map(|page| page.with_width(options.print));
                    match ext {
                        "png" => {
                            let page = page()?;
                            let pixmap = draw_page(&page, options)?;
                            let png = match options.print {
                                // 太大的图像素会压低，写实际达到的分辨率
                                Some(mm) => export::encode_png_at(&pixmap, pixmap.width() as f32 / mm * 25.4),
                                None => export::encode_png(&pixmap),
                            };
                            let png = png.map_err(|error| WbError::Io(error.to_string()))?;
                            crate::storage::fileio::write_atomic(&path, &png)?;
                            Ok(())
                        }
                        "pdf" => {
                            let pdf = pdf::export(&page()?, measure, options.background).map_err(WbError::Io)?;
                            crate::storage::fileio::write_atomic(&path, &pdf)?;
                            Ok(())
                        }
                        "excalidraw.svg" => {
                            let outline = platform::is_hand_font_installed();
                            let svg_str = svg_embed::export_page_svg(&page()?, &elements, &extras, measure, options.background, outline)
                                .ok_or(WbError::EmptyCanvas)?;
                            crate::storage::fileio::write_atomic(&path, svg_str.as_bytes())?;
                            Ok(())
                        }
                        _ => {
                            let json = file::save_with_extras(&elements, &extras, measure);
                            crate::storage::fileio::write_atomic(&path, json.as_bytes())?;
                            Ok(())
                        }
                    }
                })
                .await;
            drop(slow);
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

/// 导出超过这么久才说正在导出
const EXPORT_PATIENCE: Duration = Duration::from_millis(400);

fn draw_page(page: &Page, options: ExportOptions) -> Result<tiny_skia::Pixmap, WbError> {
    let scale = options.pixels_per_unit(page);
    crate::whiteboard::render::export_page(&mut Renderer::default(), &page.elements, page.area, scale, options.background)
        .ok_or(WbError::EmptyCanvas)
}

/// 收尾时最多等这么久：一张图不到一秒，等更久的多半是网络盘没有响应
const IMPORT_PATIENCE: Duration = Duration::from_secs(10);

/// 后台读的一批东西，读完放在这里等着加到画布上。
#[derive(Default)]
pub(super) struct Import {
    read: Mutex<Option<Vec<Imported>>>,
    ready: Condvar,
}

impl Import {
    fn finish(&self, batch: Vec<Imported>) {
        *self.read.lock().unwrap_or_else(PoisonError::into_inner) = Some(batch);
        self.ready.notify_all();
    }

    /// 最多等 `patience`，等不到时是空的。
    fn wait(&self, patience: Duration) -> Vec<Imported> {
        let read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut read, _) = self
            .ready
            .wait_timeout_while(read, patience, |read| read.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        read.take().unwrap_or_default()
    }
}

/// 从文件或剪贴板读进来、准备加到画布上的东西。
enum Imported {
    /// 白板文件（.excalidraw、.excalidraw.svg）
    Scene(file::Loaded),
    /// Mermaid 转成的图形
    Elements(Vec<Element>),
    Picture(Picture, (f32, f32)),
    Pasted(String),
    /// 图片、文件读不出来
    BadPicture,
    BadFile,
}

/// 比这还大的文件不读：图片和白板都不会这么大，全读进内存只会卡住
const MAX_IMPORT: u64 = 64 * 1024 * 1024;

fn read_limited(path: &Path) -> Option<Vec<u8>> {
    let size = std::fs::metadata(path).ok()?.len();
    (size <= MAX_IMPORT).then(|| std::fs::read(path).ok()).flatten()
}

impl Imported {
    /// 按内容认，认不出再看扩展名：带场景的 SVG 和 JSON 是白板，其余依次当图片、Mermaid。
    fn read(path: &Path, style: Style) -> Self {
        let Some(bytes) = read_limited(path) else {
            return Self::BadFile;
        };
        let extension = path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        if let Some(loaded) = svg_embed::extract_scene_json(&bytes).and_then(|scene| file::load(&scene)) {
            return Self::Scene(loaded);
        }
        if matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "webp" | "svg") {
            return match picture::from_bytes(bytes) {
                Some((picture, size)) => Self::Picture(picture, size),
                None => Self::BadPicture,
            };
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            // 扩展名不认识的图片
            Err(error) => {
                return match picture::from_bytes(error.into_bytes()) {
                    Some((picture, size)) => Self::Picture(picture, size),
                    None => Self::BadFile,
                };
            }
        };
        if let Some(loaded) = file::load(&text) {
            return Self::Scene(loaded);
        }
        mermaid::import(&text, style).map_or(Self::BadFile, Self::Elements)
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
    fn unfinished_imports_are_waited_for_and_added_once() {
        let import = Arc::new(Import::default());
        assert!(import.wait(Duration::ZERO).is_empty());
        let reading = import.clone();
        let reader = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            reading.finish(vec![Imported::BadPicture]);
        });
        assert_eq!(import.wait(IMPORT_PATIENCE).len(), 1);
        assert!(import.wait(Duration::ZERO).is_empty());
        reader.join().unwrap();
    }

    #[test]
    fn typing_keys_are_left_to_the_input_method() {
        let mut editor = Editor::new(measure, 42);
        editor.set_tool(Tool::Create(Kind::Text));
        editor.pointer_down(vec2(10., 10.), PointerButton::Left, Modifiers::default(), 1);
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
