//! 全局与 WYSIWYG 模式快捷键分发（`on_key_down`）。

use gpui_kit::{App, Context, KeyBinding, KeyDownEvent, Keystroke, Window};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::input::{
    CopyLineDown, CopyLineUp, DeleteLine, MoveLineDown, MoveLineUp, SelectAllOccurrences, SelectNextOccurrence,
    ToggleComments,
};

use crate::markdown::lang;
use crate::markdown::richtext::{InlineFormat, LeafAddr, RichBlock, RichDoc};
use crate::storage;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::immersive::ImmersiveKind;
use crate::workspace::ops::zoom::EDITOR_ZOOM_STEP;
use crate::workspace::substates::asr::DictationTarget;
use crate::workspace::types::{
    EditorViewMode, SLASH_GRID_COLS, SLASH_GRID_INDICES, SLASH_SPECS, SettingsPage,
};

gpui_kit::actions!(plume, [EditorTab, EditorShiftTab]);

/// 工作区的按键上下文。gpui-base 的 Root 把 Tab 绑成了“焦点切到下一个控件”，按键绑定又先于
/// `on_key_down` 执行，编辑区就收不到 Tab；在更深一层的上下文里把 Tab 绑回编辑区自己处理。
pub(crate) const KEY_CONTEXT: &str = "MarkdownWorkspace";

/// 源码编辑器外面一层的按键上下文
pub(crate) const SOURCE_KEY_CONTEXT: &str = "MarkdownSource";

/// 只在源码编辑器里生效。Ctrl+D 在输入框里本来是向后删一个字符，Alt+↑/↓ 是切换函数签名提示，
/// 这里后注册，同一层上下文里以后注册的为准。删除整行没有用 VS Code 的 Ctrl+Shift+K，
/// 那是插入代码块，两种模式都能用
const SOURCE_INPUT: &str = "MarkdownSource > Input";

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", EditorTab, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", EditorShiftTab, Some(KEY_CONTEXT)),
        KeyBinding::new("ctrl-d", SelectNextOccurrence, Some(SOURCE_INPUT)),
        KeyBinding::new("ctrl-shift-l", SelectAllOccurrences, Some(SOURCE_INPUT)),
        KeyBinding::new("alt-up", MoveLineUp, Some(SOURCE_INPUT)),
        KeyBinding::new("alt-down", MoveLineDown, Some(SOURCE_INPUT)),
        KeyBinding::new("alt-shift-up", CopyLineUp, Some(SOURCE_INPUT)),
        KeyBinding::new("alt-shift-down", CopyLineDown, Some(SOURCE_INPUT)),
        KeyBinding::new("ctrl-shift-backspace", DeleteLine, Some(SOURCE_INPUT)),
        KeyBinding::new("alt-shift-a", ToggleComments, Some(SOURCE_INPUT)),
    ]);
}

impl MarkdownWorkspace {
    /// Tab / Shift+Tab：焦点在编辑区时交给编辑区（列表缩进、表格换格、代码块缩进、菜单选中），
    /// 在侧栏输入框等别处时照常切换焦点
    pub(in crate::workspace) fn on_editor_tab(&mut self, shift: bool, window: &mut Window, cx: &mut Context<Self>) {
        // 放映时吃掉 Tab：既不改文档，也不让焦点跳出放映层
        if self.presenting() {
            return;
        }
        if !self.focus_handle.is_focused(window) {
            cx.propagate();
            return;
        }
        let Ok(keystroke) = Keystroke::parse(if shift { "shift-tab" } else { "tab" }) else {
            cx.propagate();
            return;
        };
        let event = KeyDownEvent { keystroke, is_held: false, prefer_character_input: false };
        self.on_key_down(&event, window, cx);
    }

    pub(in crate::workspace) fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // 放映时文档只读：焦点不在放映层（被菜单、命令面板带走后还回编辑区）的按键也交给放映处理
        if self.presenting() {
            self.on_present_key(event, window, cx);
            return;
        }
        // 图片查看器与白板编辑器打开时均为模态：没被它们处理的按键不落到文档上
        if window.has_active_dialog(cx)
            || self.image_viewer.is_some()
            || self.whiteboard_editor.is_some()
        {
            let m = &event.keystroke.modifiers;
            if m.alt
                && (m.shift || window.modifiers().shift)
                && !m.control
                && event.keystroke.key == "v"
                && self.whiteboard_editor.is_some()
                && !window.has_active_dialog(cx)
            {
                self.toggle_dictation(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        let key = event.keystroke.key.as_str();
        // 异步文档加载骨架屏展示期间：Esc 取消载入（若来自主页则返回主页），其它按键不落到背后旧文档
        if let Some(pending) = self.pending_doc_open.as_ref() {
            if key == "escape" {
                let return_home = pending.from_home;
                self.cancel_pending_doc_open();
                if return_home {
                    self.toggle_home_page(true, window, cx);
                } else {
                    self.focus_active_editor(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
            }
            return;
        }
        // 白板异步加载过渡层打开期间：Esc 取消载入并淡出，其它按键不落到背后正文
        if self.whiteboard_loading.as_ref().is_some_and(|l| l.is_active()) {
            if key == "escape" {
                self.cancel_whiteboard_loading(cx);
                window.focus(&self.focus_handle, cx);
                cx.stop_propagation();
            }
            return;
        }
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        // 按住 Shift 按数字或符号键时，gpui 报的是上档字符（`?`、`&`）并去掉 Shift，要再看窗口记下的修饰键
        let shift = event.keystroke.modifiers.shift || window.modifiers().shift;
        let alt = event.keystroke.modifiers.alt;

        if self.overlay.command_palette.is_some() {
            if key == "escape" || (ctrl && !alt && key == "p") {
                self.close_command_palette(true, window, cx);
                cx.stop_propagation();
            }
            return;
        }
        // 版本历史也是模态：按键不落到文档上
        if self.history.open {
            if key == "escape" {
                self.close_history(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        // 全局搜索同样是模态：没被它处理的按键不落到文档上，只放行切到命令面板
        if self.global_search.open {
            match key {
                "escape" => self.close_global_search(true, window, cx),
                "f" if ctrl && shift && !alt => self.close_global_search(true, window, cx),
                "p" if ctrl && !alt => self.open_command_palette(window, cx),
                _ => return,
            }
            cx.stop_propagation();
            return;
        }

        if key == "escape" && (self.overlay.emoji_picker.is_some() || self.overlay.block_menu.is_some()) {
            self.overlay.emoji_picker = None;
            self.overlay.block_menu = None;
            window.focus(&self.focus_handle, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key == "escape" && self.playing_video_id.is_some() {
            self.stop_inline_video();
            window.focus(&self.focus_handle, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self.handle_wiki_autocomplete_key(key, window, cx) {
            cx.stop_propagation();
            return;
        }

        // `:keyword` Emoji 自动补全菜单打开时优先接管上下方向键、回车、Tab 与 Esc
        if self.overlay.emoji_autocomplete.is_some() {
            let matches = self.emoji_autocomplete_matches();
            match key {
                "escape" => {
                    self.overlay.emoji_autocomplete = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "up" if !matches.is_empty() => {
                    if let Some(ac) = &mut self.overlay.emoji_autocomplete {
                        ac.selected = if ac.selected == 0 {
                            matches.len() - 1
                        } else {
                            ac.selected - 1
                        };
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "down" if !matches.is_empty() => {
                    if let Some(ac) = &mut self.overlay.emoji_autocomplete {
                        ac.selected = (ac.selected + 1) % matches.len();
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" | "tab" if !matches.is_empty() => {
                    let sel = self
                        .overlay.emoji_autocomplete
                        .as_ref()
                        .map_or(0, |ac| ac.selected.min(matches.len() - 1));
                    let glyph = matches[sel].as_str().to_string();
                    self.apply_emoji_autocomplete(&glyph, window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // ``` 围栏语言自动补全菜单打开时优先接管上下方向键、回车、Tab 与 Esc
        if let Some(fence) = &self.overlay.fence_menu {
            let matches = lang::filter_languages(&fence.query);
            match key {
                "escape" => {
                    self.overlay.fence_menu = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "up" if !matches.is_empty() => {
                    let mut next_sel = 0;
                    if let Some(f) = &mut self.overlay.fence_menu {
                        f.selected = if f.selected == 0 {
                            matches.len() - 1
                        } else {
                            f.selected - 1
                        };
                        next_sel = f.selected;
                    }
                    self.overlay.fence_scroll.scroll_to_item(next_sel);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "down" if !matches.is_empty() => {
                    let mut next_sel = 0;
                    if let Some(f) = &mut self.overlay.fence_menu {
                        f.selected = (f.selected + 1) % matches.len();
                        next_sel = f.selected;
                    }
                    self.overlay.fence_scroll.scroll_to_item(next_sel);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" | "tab" => {
                    let chosen = if !matches.is_empty() {
                        let sel = self
                            .overlay.fence_menu
                            .as_ref()
                            .map_or(0, |f| f.selected.min(matches.len() - 1));
                        matches[sel].token.to_string()
                    } else {
                        self.overlay.fence_menu
                            .as_ref()
                            .map(|f| f.query.clone())
                            .unwrap_or_default()
                    };
                    self.apply_fence_language(chosen, window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // `/` 斜杠菜单打开时优先接管方向键（支持顶部 6 列基础网格 2D 导航）、回车与 Esc
        if self.overlay.slash_menu.is_some() {
            let locale = Self::locale(cx);
            let matches = self.filtered_slash_indices(locale);
            let is_grid_mode = self
                .overlay.slash_menu
                .as_ref()
                .is_some_and(|s| s.query.trim().is_empty());
            let grid_len = if is_grid_mode {
                SLASH_GRID_INDICES.len()
            } else {
                0
            };
            match key {
                "escape" => {
                    self.overlay.slash_menu = None;
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "left" if is_grid_mode && !matches.is_empty() => {
                    if let Some(s) = &mut self.overlay.slash_menu
                        && s.selected < grid_len
                    {
                        s.selected = if s.selected == 0 {
                            grid_len - 1
                        } else {
                            s.selected - 1
                        };
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                }
                "right" if is_grid_mode && !matches.is_empty() => {
                    if let Some(s) = &mut self.overlay.slash_menu
                        && s.selected < grid_len
                    {
                        s.selected = (s.selected + 1) % grid_len;
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                }
                "up" if !matches.is_empty() => {
                    if let Some(s) = &mut self.overlay.slash_menu {
                        if is_grid_mode && s.selected < grid_len {
                            if s.selected >= SLASH_GRID_COLS {
                                s.selected -= SLASH_GRID_COLS;
                            } else {
                                s.selected = matches.len() - 1;
                            }
                        } else if is_grid_mode && s.selected == grid_len {
                            s.selected = grid_len.saturating_sub(1);
                        } else {
                            s.selected = if s.selected == 0 {
                                matches.len() - 1
                            } else {
                                s.selected - 1
                            };
                        }
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "down" if !matches.is_empty() => {
                    if let Some(s) = &mut self.overlay.slash_menu {
                        if is_grid_mode && s.selected < grid_len {
                            if s.selected + SLASH_GRID_COLS < grid_len {
                                s.selected += SLASH_GRID_COLS;
                            } else if grid_len < matches.len() {
                                s.selected = grid_len;
                            } else {
                                s.selected %= SLASH_GRID_COLS;
                            }
                        } else {
                            s.selected = (s.selected + 1) % matches.len();
                        }
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "enter" | "tab" if !matches.is_empty() => {
                    let sel = self.overlay.slash_menu.as_ref().map_or(0, |s| s.selected);
                    if let Some(&spec_idx) = matches.get(sel) {
                        self.execute_slash_kind(SLASH_SPECS[spec_idx].kind, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        if self.handle_home_key(event, window, cx) || self.handle_release_notes_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }

        match key {
            "f8" if !self.show_home && !ctrl && !alt => {
                self.prefs.focus_mode = !self.prefs.focus_mode;
                storage::save_prefs(&self.prefs);
                cx.notify();
                return;
            }
            // F5 从第一页放映，Shift+F5 从当前页放映（放映中的按键由放映层处理，到不了这里）
            "f5" if !self.show_home && !ctrl && !alt => {
                self.start_presentation(shift, window, cx);
                cx.stop_propagation();
                return;
            }
            "f11" if !self.show_home && !ctrl && !alt => {
                self.toggle_immersive(ImmersiveKind::Focus, window, cx);
                cx.stop_propagation();
                return;
            }
            "f9" if !self.show_home && !ctrl && !alt => {
                self.prefs.typewriter_mode = !self.prefs.typewriter_mode;
                storage::save_prefs(&self.prefs);
                self.ensure_caret_visible(cx);
                cx.notify();
                return;
            }
            "escape" => {
                if self.show_home && !self.home.settings_open && !self.home_search_input.read(cx).value().is_empty() {
                    self.close_home_search(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if self.editing_code_lang_id.is_some() {
                    self.editing_code_lang_id = None;
                    window.focus(&self.focus_handle, cx);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if self.code_find.is_open() {
                    self.close_code_find(true, window, cx);
                    cx.stop_propagation();
                    return;
                }
                if self.find.open {
                    self.close_find_panel(true, window, cx);
                    cx.stop_propagation();
                    return;
                }
                if self.asr.bar_should_show(DictationTarget::Document) && !self.asr.is_dictating() {
                    self.dismiss_dictation_bar(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if self
                    .meeting
                    .as_ref()
                    .is_some_and(|m| m.editing_entry_id.is_some())
                {
                    self.meeting_cancel_edit_entry(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if self
                    .meeting
                    .as_ref()
                    .is_some_and(|m| m.renaming_entry_id.is_some())
                {
                    self.meeting_cancel_rename_speaker(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if let Some(head) = self.head_pos().filter(|_| self.cross_selection().is_some()) {
                    self.place_caret(head.leaf, Caret::new(head.offset), false);
                    cx.notify();
                    return;
                }
                if self.selected_image.is_some()
                    || self.editing_mermaid_id.is_some()
                    || self.editing_html_id.is_some()
                    || self.table_resize_block_id.is_some()
                {
                    self.selected_image = None;
                    self.editing_mermaid_id = None;
                    self.collapse_expanded_block_keeping_viewport(None);
                    self.editing_html_id = None;
                    self.table_resize_block_id = None;
                    self.table_resize_hover = None;
                    window.focus(&self.focus_handle, cx);
                    cx.notify();
                    return;
                }
                if self.shortcuts_open {
                    self.set_shortcuts_open(false, window, cx);
                    cx.stop_propagation();
                    return;
                }
                if self.show_home && self.home.settings_open {
                    if self.home.settings_page == SettingsPage::About && self.home.release_notes_open {
                        self.home.close_release_notes();
                        cx.notify();
                    } else {
                        self.close_settings_page(cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                // 最后才退出专注模式等沉浸界面：前面的选区、编辑态、浮层都先各自收掉
                if self.immersive.is_some() {
                    self.exit_immersive(window, cx);
                    cx.stop_propagation();
                    return;
                }
            }
            _ => {}
        }

        if ctrl {
            match key {
                "p" if !alt => {
                    self.open_command_palette(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "," if !alt => {
                    self.open_settings_page(None, window, cx);
                    cx.stop_propagation();
                    return;
                }
                // 切换主页 / 返回编辑（Ctrl+Shift+H）
                "h" if shift && !alt => {
                    if self.show_home && self.home.settings_open {
                        self.close_settings_page(cx);
                    } else {
                        let next = !self.show_home;
                        self.toggle_home_page(next, window, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                // 打开独立白板草稿（Ctrl+Shift+B，主页和文档页均可用）
                "b" if shift && !alt => {
                    self.open_scratch_whiteboard(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "s" if !self.show_home && !alt => {
                    self.save_file(shift, false, window, cx);
                    return;
                }
                "o" if shift && !alt => {
                    self.open_folder_dialog(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "o" if !alt => {
                    self.open_file_dialog(window, cx);
                    return;
                }
                "n" if !shift && !alt => {
                    self.new_file_immediate(window, cx);
                    return;
                }
                // 恢复刚关闭的文件标签（Ctrl+Shift+T）
                "t" if shift && !alt => {
                    self.reopen_closed_tab(window, cx);
                    cx.stop_propagation();
                    return;
                }
                // 标签：Ctrl+W 关闭，Ctrl+Tab / Ctrl+PageDown 下一个，Ctrl+Shift+Tab / Ctrl+PageUp 上一个
                "w" if !shift && !alt && !self.show_home => {
                    let ix = self.active_tab;
                    self.close_tab(ix, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "tab" if !alt => {
                    self.cycle_tab(!shift, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "pagedown" | "pageup" if !alt => {
                    self.cycle_tab(key == "pagedown", window, cx);
                    cx.stop_propagation();
                    return;
                }
                // 在整个工作区里搜索（Ctrl+Shift+F）
                "f" if shift && !alt => {
                    self.open_global_search(window, cx);
                    cx.stop_propagation();
                    return;
                }
                // 聚焦侧边栏文件树（Ctrl+Shift+E）
                "e" if shift && !alt && !self.show_home => {
                    self.focus_file_tree(window, cx);
                    cx.stop_propagation();
                    return;
                }
                // 切换浮动格式工具栏（Ctrl+Shift+\，仅所见即所得模式有效）
                "\\" | "|" if shift && !alt && !self.show_home => {
                    if self.mode == EditorViewMode::Wysiwyg {
                        let next = !self.prefs.format_bar_open;
                        self.set_format_bar_open(next, cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                "\\" if !shift && !alt && !self.show_home => {
                    let next = !self.prefs.sidebar_open;
                    self.set_sidebar_open(next, cx);
                    cx.stop_propagation();
                    return;
                }
                // 切换右侧快捷键速查面板（兼容 Ctrl+Shift+/ 与 Ctrl+?）
                "/" | "?" if shift && !alt => {
                    let next = !self.shortcuts_open;
                    self.set_shortcuts_open(next, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "/" if !shift && !alt && !self.show_home => {
                    let next = if self.mode == EditorViewMode::SourceCode {
                        EditorViewMode::Wysiwyg
                    } else {
                        EditorViewMode::SourceCode
                    };
                    self.set_mode(next, window, cx);
                    return;
                }
                // 编辑器等比缩放：Ctrl+= 放大、Ctrl+- 缩小、Ctrl+Shift+0 重置为 100%（保留 Ctrl+0 设正文）
                "=" | "+" if !alt && !self.show_home => {
                    self.apply_editor_zoom_delta(EDITOR_ZOOM_STEP, EDITOR_ZOOM_STEP, cx);
                    cx.stop_propagation();
                    return;
                }
                "-" | "_" if !alt && !self.show_home => {
                    self.apply_editor_zoom_delta(-EDITOR_ZOOM_STEP, EDITOR_ZOOM_STEP, cx);
                    cx.stop_propagation();
                    return;
                }
                "0" | ")" if shift && !alt && !self.show_home => {
                    self.reset_editor_zoom(cx);
                    cx.stop_propagation();
                    return;
                }
                "t" if !shift && !alt && !self.show_home => {
                    self.open_table_dialog(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "f" if !shift && !alt && self.show_home && !self.home.settings_open => {
                    self.focus_home_search(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "f" if !shift && !alt && !self.show_home => {
                    self.open_find_panel(false, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "h" if !shift && !alt && !self.show_home => {
                    self.open_find_panel(true, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "b" if !shift && !alt && !self.show_home => {
                    self.apply_inline_format(InlineFormat::Bold, window, cx);
                    return;
                }
                // 插入本地图片（Ctrl+Shift+I）
                "i" if shift && !alt && !self.show_home => {
                    self.insert_image_dialog(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "i" if !shift && !alt && !self.show_home => {
                    self.apply_inline_format(InlineFormat::Italic, window, cx);
                    return;
                }
                "`" if !shift && !alt && !self.show_home => {
                    self.apply_inline_format(InlineFormat::Code, window, cx);
                    return;
                }
                // 插入代码块（Ctrl+Shift+K）
                "k" if shift && !alt && !self.show_home => {
                    self.insert_code_block(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "k" if !shift && !alt && !self.show_home => {
                    self.open_link_dialog(window, cx);
                    return;
                }
                // 插入数学公式块（Ctrl+Shift+M）
                "m" if shift && !alt && !self.show_home => {
                    self.insert_math_block(window, cx);
                    cx.stop_propagation();
                    return;
                }
                // 插入 Mermaid 矢量图表（Ctrl+Shift+G）
                "g" if shift && !alt && !self.show_home => {
                    self.insert_mermaid(window, cx);
                    cx.stop_propagation();
                    return;
                }
                // 插入文内白板（Ctrl+Shift+D）
                "d" if shift && !alt && !self.show_home => {
                    self.insert_whiteboard(window, cx);
                    cx.stop_propagation();
                    return;
                }
                // 块级结构切换：引用（Ctrl+Shift+Q）、有序（7）、无序（8）、待办（9）
                "q" if shift && !alt && !self.show_home => {
                    self.toggle_block_structure("> ", RichDoc::toggle_blockquote, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "7" | "&" if shift && !alt && !self.show_home => {
                    self.toggle_block_structure("1. ", RichDoc::toggle_ordered_list, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "8" | "*" if shift && !alt && !self.show_home => {
                    self.toggle_block_structure("- ", RichDoc::toggle_bullet_list, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "9" | "(" if shift && !alt && !self.show_home => {
                    self.toggle_block_structure("- [ ] ", RichDoc::toggle_task_list, window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // 进入 / 退出会议模式（Alt+Shift+M，主页与编辑页均可用）
        if alt && shift && !ctrl && key == "m" {
            self.toggle_meeting_mode(window, cx);
            cx.stop_propagation();
            return;
        }

        if self.show_home {
            return;
        }

        // Alt+1..8 直达对应标签，Alt+9 直达最后一个标签（Ctrl+0..6 留给设置标题级别）
        if alt && !ctrl && !shift
            && let Some(n @ 1..=9) = key.parse::<usize>().ok()
        {
            let target = if n == 9 { self.tabs.len().saturating_sub(1) } else { n - 1 };
            if target < self.tabs.len() {
                self.switch_tab(target, window, cx);
            }
            cx.stop_propagation();
            return;
        }

        // Alt+F：光标在普通代码块内时打开当前代码块局部查找/替换（不与文档级 Ctrl+F / 全局 Ctrl+Shift+F 冲突）
        if alt && !ctrl && !shift && key == "f" && self.open_current_code_block_find(false, window, cx) {
            cx.stop_propagation();
            return;
        }

        if alt && shift && !ctrl {
            match key {
                "5" | "%" => {
                    self.apply_inline_format(InlineFormat::Strikethrough, window, cx);
                    cx.stop_propagation();
                    return;
                }
                // 轮换正文页宽：标准 → 较宽 → 全宽
                "w" => {
                    self.cycle_page_width(cx);
                    cx.stop_propagation();
                    return;
                }
                // 格式化当前代码块（支持 LogEase SPL / Splunk SPL）
                "f" if self.format_current_code_block(window, cx) => {
                    cx.stop_propagation();
                    return;
                }
                // 开始 / 停止实时语音听写（本地离线 tinyasr）
                "v" => {
                    self.toggle_dictation(window, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {}
            }
        }

        // 源码模式 Ctrl+Shift+V 粘贴纯文本（Ctrl+V 的格式转换在根节点截获输入框的 Paste 动作，见
        // `paste_into_source`：按键绑定先于 on_key_down，走到这里时输入框早已粘贴过了）
        if self.mode == EditorViewMode::SourceCode
            && ctrl
            && shift
            && !alt
            && key == "v"
            && self.source_editor_focused(window, cx)
        {
            self.paste_plain_text(window, cx);
            cx.stop_propagation();
            return;
        }

        // 焦点不在输入框里时，源码模式下 Ctrl+V 若剪贴板为截图或本地图片/视频文件，自动缓存并插入对应 Markdown / <video> 语法
        if self.mode == EditorViewMode::SourceCode
            && ctrl
            && !shift
            && !alt
            && key == "v"
            && !self.source_editor_focused(window, cx)
            && self.paste_media_into_source(window, cx)
        {
            cx.stop_propagation();
            return;
        }

        if self.mode != EditorViewMode::Wysiwyg || !self.focus_handle.is_focused(window) {
            return;
        }

        // AltGr 打字（波兰语 ą、ż、ć 等）在 Windows 上报成 Ctrl+Alt：是在输入字符，不能当成全选、撤销、复制
        if ctrl && alt && event.prefer_character_input {
            return;
        }

        // 菜单键；很多笔记本没有这个键，Windows 里 Shift+F10 和它一样
        if matches!((key, shift), ("menu", false) | ("f10", true)) && !ctrl && !alt {
            self.open_editor_menu_at_caret(cx);
            cx.stop_propagation();
            return;
        }

        // 有单元格选区时 Esc / Delete / Ctrl+C / Ctrl+X 作用在选中的格子上
        if self.table_ui.sel.is_some() && self.table_ui_key(key, ctrl, window, cx) {
            cx.stop_propagation();
            return;
        }

        // Alt+Up / Alt+Down 上下移动当前块
        if alt && !ctrl {
            match key {
                "up" => {
                    self.apply_block_move(true, window, cx);
                    return;
                }
                "down" => {
                    self.apply_block_move(false, window, cx);
                    return;
                }
                _ => {}
            }
        }

        if ctrl {
            match key {
                "z" if shift => {
                    self.do_redo(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "y" => {
                    self.do_redo(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "z" => {
                    self.do_undo(window, cx);
                    cx.stop_propagation();
                    return;
                }
                "a" => {
                    match select_all_target(
                        &self.doc,
                        self.cursor_leaf,
                        self.anchor_leaf,
                        (self.cursor_anchor, self.cursor_head.index),
                    ) {
                        Some(SelectAll::Text(start_leaf, start_off, end_leaf, end_off)) => {
                            self.select_text_range(start_leaf, start_off, end_leaf, end_off);
                        }
                        Some(SelectAll::Table(idx)) => self.select_whole_table(idx),
                        None => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                "home" | "end" => {
                    // 文档开头/结尾，按住 Shift 时选到那里
                    let leaves = self.doc.ordered_leaves();
                    let target = if key == "home" { leaves.first() } else { leaves.last() };
                    if let Some(&(_, addr)) = target {
                        let offset = if key == "home" {
                            0
                        } else {
                            self.doc.leaf_rendered_text(addr).len()
                        };
                        self.place_caret(addr, Caret::new(offset), shift);
                        self.smooth_scroll_to_leaf(addr, window, cx);
                        cx.notify();
                    }
                    return;
                }
                "c" => {
                    self.copy_selection(shift || self.prefs.copy_markdown_by_default, window, cx);
                    return;
                }
                "x" => {
                    self.cut_selection(window, cx);
                    return;
                }
                "v" if shift => {
                    self.paste_plain_text(window, cx);
                    return;
                }
                "v" => {
                    self.paste_from_clipboard(window, cx);
                    return;
                }
                "left" => {
                    self.move_horizontal(false, true, shift, cx);
                    return;
                }
                "right" => {
                    self.move_horizontal(true, true, shift, cx);
                    return;
                }
                "backspace" => {
                    self.handle_wysiwyg_backspace(true, window, cx);
                    return;
                }
                "enter" => {
                    self.handle_wysiwyg_enter(true, shift, window, cx);
                    cx.stop_propagation();
                    return;
                }
                "[" | "]" => {
                    self.handle_wysiwyg_indent(key == "[", cx);
                    cx.stop_propagation();
                    return;
                }
                "0" | "1" | "2" | "3" | "4" | "5" | "6" if !shift && !alt => {
                    let level = key.parse::<u8>().unwrap_or(0);
                    let idx = self.current_block_index();
                    self.doc.set_heading_level(idx, level);
                    cx.notify();
                    return;
                }
                _ => return,
            }
        }

        match key {
            "enter" => {
                self.handle_wysiwyg_enter(false, shift, window, cx);
                cx.stop_propagation();
            }
            "backspace" => self.handle_wysiwyg_backspace(false, window, cx),
            "delete" => self.handle_wysiwyg_delete(window, cx),
            "left" => self.move_horizontal(false, false, shift, cx),
            "right" => self.move_horizontal(true, false, shift, cx),
            "up" => self.move_vertical(false, shift, cx),
            "down" => self.move_vertical(true, shift, cx),
            "pageup" => self.scroll_page(false, cx),
            "pagedown" => self.scroll_page(true, cx),
            "home" | "end" => {
                if let Some(addr) = self.cursor_leaf {
                    let end = key == "end";
                    let caret = self.visual_line_edge(addr, end).unwrap_or_else(|| {
                        Caret::new(if end { self.doc.leaf_rendered_text(addr).len() } else { 0 })
                    });
                    self.place_caret(addr, caret, shift);
                    self.ensure_caret_visible(cx);
                    cx.notify();
                }
            }
            "tab" => self.handle_wysiwyg_tab(shift, cx),
            _ => {}
        }
    }

    fn toggle_block_structure(
        &mut self,
        source_prefix: &str,
        wysiwyg_op: fn(&mut RichDoc, usize),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.insert_source_snippet(source_prefix, window, cx) {
            return;
        }
        let idx = self.current_block_index();
        wysiwyg_op(&mut self.doc, idx);
        self.clamp_cursor_after_doc_change();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }
}

impl MarkdownWorkspace {
    /// 选中一段文字（起点落在 `start_leaf`，光标停在 `end_leaf`），同时取消单元格选区
    pub(in crate::workspace) fn select_text_range(
        &mut self,
        start_leaf: LeafAddr,
        start_off: usize,
        end_leaf: LeafAddr,
        end_off: usize,
    ) {
        self.table_ui.sel = None;
        self.place_caret(start_leaf, Caret::new(start_off), false);
        if start_leaf != end_leaf || start_off != end_off {
            self.place_caret(end_leaf, Caret::new(end_off), true);
        }
    }

    /// 全选整篇文档
    pub(in crate::workspace) fn select_whole_document(&mut self) {
        if let Some(SelectAll::Text(start_leaf, start_off, end_leaf, end_off)) = whole_document(&self.doc) {
            self.select_text_range(start_leaf, start_off, end_leaf, end_off);
        }
    }
}

/// `Ctrl+A` 这一次要选中的东西
#[derive(Debug, PartialEq, Eq)]
enum SelectAll {
    /// 一段文字：(起点叶子, 起点偏移, 终点叶子, 终点偏移)
    Text(LeafAddr, usize, LeafAddr, usize),
    /// 这张表（块下标）的全部单元格
    Table(usize),
}

/// 计算 WYSIWYG 模式 `Ctrl+A` 这一次选中的范围，逐级扩大：
/// - 代码块、公式块或源码 HTML 块：第一次只选块内全文；块内已经全选时再按一次扩大到整篇文档（同 Typora）；
///   空块里始终留在块内。
/// - 表格单元格：第一次只选当前格子的文字；格子已经全选或是空格子时选中整张表。
///   整张表选中后那一级由单元格选区处理（`table_ui_key`），再按一次扩大到整篇文档。
/// - 其余普通正文块或已有跨块选区时，全选整篇文档。
///
/// `selection` 是同一叶子内的 `(锚点偏移, 光标偏移)`。
fn select_all_target(
    doc: &RichDoc,
    cursor_leaf: Option<LeafAddr>,
    anchor_leaf: Option<LeafAddr>,
    selection: (usize, usize),
) -> Option<SelectAll> {
    let is_cross = anchor_leaf.is_some_and(|a| Some(a) != cursor_leaf);
    if !is_cross && let Some(addr) = cursor_leaf {
        let len = doc.leaf_rendered_text(addr).len();
        let (a, b) = selection;
        let whole_leaf_selected = len > 0 && a.min(b) == 0 && a.max(b) >= len;
        match addr {
            LeafAddr::Block(idx)
                if matches!(
                    doc.blocks.get(idx),
                    Some(RichBlock::CodeBlock { .. } | RichBlock::MathBlock { .. } | RichBlock::HtmlBlock { .. })
                ) && !whole_leaf_selected =>
            {
                return Some(SelectAll::Text(addr, 0, addr, len));
            }
            LeafAddr::TableCell { block, .. } => {
                return Some(if len > 0 && !whole_leaf_selected {
                    SelectAll::Text(addr, 0, addr, len)
                } else {
                    SelectAll::Table(block)
                });
            }
            _ => {}
        }
    }
    whole_document(doc)
}

fn whole_document(doc: &RichDoc) -> Option<SelectAll> {
    let leaves = doc.ordered_leaves();
    let (&(_, first), &(_, last)) = (leaves.first()?, leaves.last()?);
    let len = doc.leaf_rendered_text(last).len();
    Some(SelectAll::Text(first, 0, last, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_a_selects_only_code_block_when_caret_is_inside_code_block() {
        let doc = RichDoc::from_markdown(
            "Intro paragraph\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\nOutro paragraph\n",
            None,
        );
        let code_idx = doc
            .blocks
            .iter()
            .position(|b| matches!(b, RichBlock::CodeBlock { .. }))
            .expect("code block present");
        let code_addr = LeafAddr::Block(code_idx);
        let code_len = doc.leaf_rendered_text(code_addr).len();
        assert!(code_len > 0);

        // 光标在代码块内：Ctrl+A 仅全选代码块正文
        assert_eq!(
            select_all_target(&doc, Some(code_addr), None, (0, 0)),
            Some(SelectAll::Text(code_addr, 0, code_addr, code_len))
        );

        // 光标在普通段落内：Ctrl+A 全选整篇文档
        let leaves = doc.ordered_leaves();
        let first = leaves.first().unwrap().1;
        let last = leaves.last().unwrap().1;
        let last_len = doc.leaf_rendered_text(last).len();
        assert_eq!(
            select_all_target(&doc, Some(first), None, (0, 0)),
            Some(SelectAll::Text(first, 0, last, last_len))
        );

        // 空代码块内同样留守块内，不误选整篇文档
        let empty_doc = RichDoc::from_markdown("Before\n\n```\n```\n\nAfter\n", None);
        let empty_idx = empty_doc
            .blocks
            .iter()
            .position(|b| matches!(b, RichBlock::CodeBlock { .. }))
            .expect("empty code block present");
        let empty_addr = LeafAddr::Block(empty_idx);
        assert_eq!(
            select_all_target(&empty_doc, Some(empty_addr), None, (0, 0)),
            Some(SelectAll::Text(empty_addr, 0, empty_addr, 0))
        );

        // 代码块内已全选（正选或反选）时再按 Ctrl+A：扩大到整篇文档
        for selection in [(0, code_len), (code_len, 0)] {
            assert_eq!(
                select_all_target(&doc, Some(code_addr), None, selection),
                Some(SelectAll::Text(first, 0, last, last_len))
            );
        }
        // 只选了一部分：仍先全选代码块
        assert_eq!(
            select_all_target(&doc, Some(code_addr), None, (1, code_len)),
            Some(SelectAll::Text(code_addr, 0, code_addr, code_len))
        );
    }

    #[test]
    fn ctrl_a_in_table_cell_selects_cell_then_whole_table() {
        let doc = RichDoc::from_markdown("Intro\n\n| A | B |\n| --- | --- |\n| hello |  |\n\nOutro\n", None);
        let table_idx = doc
            .blocks
            .iter()
            .position(|b| matches!(b, RichBlock::Table { .. }))
            .expect("table present");
        let cell = LeafAddr::TableCell { block: table_idx, row: Some(0), col: 0 };
        let cell_len = doc.leaf_rendered_text(cell).len();
        assert_eq!(cell_len, "hello".len());

        // 第一次：只选当前格子的文字（光标在中间或只选了一部分都一样）
        for selection in [(0, 0), (2, 2), (1, 3)] {
            assert_eq!(
                select_all_target(&doc, Some(cell), None, selection),
                Some(SelectAll::Text(cell, 0, cell, cell_len))
            );
        }
        // 格子已经全选（正选或反选）：选中整张表
        for selection in [(0, cell_len), (cell_len, 0)] {
            assert_eq!(
                select_all_target(&doc, Some(cell), None, selection),
                Some(SelectAll::Table(table_idx))
            );
        }
        // 空格子没有文字可选，直接选中整张表
        let empty = LeafAddr::TableCell { block: table_idx, row: Some(0), col: 1 };
        assert_eq!(
            select_all_target(&doc, Some(empty), None, (0, 0)),
            Some(SelectAll::Table(table_idx))
        );
        // 已经是跨格子的文字选区：照旧全选整篇文档
        let header = LeafAddr::TableCell { block: table_idx, row: None, col: 0 };
        assert_eq!(select_all_target(&doc, Some(cell), Some(header), (0, 2)), whole_document(&doc));
    }
}
