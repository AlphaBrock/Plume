//! `Ctrl+P` 全局命令面板：命令检索、快捷键提示、焦点陷阱与命令分发执行。

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::{
    AnyElement, Context, Hsla, InteractiveElement, IntoElement, KeyDownEvent, Keystroke,
    MouseButton, ParentElement, Styled, Window, div, px, rgba,
};
use gpui_kit::component::{ActiveTheme, FocusTrapElement, IndexPath, h_flex};
use gpui_kit::component::command::{Command, CommandGroup, CommandItem};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::prelude::*;

use crate::markdown::style::AlertKind;
use crate::storage;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::immersive::ImmersiveKind;
use crate::workspace::types::{CommandPaletteOverlay, EditorViewMode, PaletteAction, lucide_icon};

impl MarkdownWorkspace {
    pub(in crate::workspace) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        self.close_global_search(false, window, cx);
        self.close_anchored_overlays();
        self.command_state
            .update(cx, |s, cx| s.set_query("", window, cx));

        let mut sections: Vec<(String, Vec<(CommandItem, PaletteAction)>)> = Vec::new();

        // Group 1: Document Headings
        let headings = self.doc.outline();
        if !headings.is_empty() {
            let items = headings
                .into_iter()
                .map(|h| {
                    let title = if h.title.is_empty() {
                        locale.text("untitled_heading").to_string()
                    } else {
                        h.title
                    };
                    let icon_path = match h.level {
                        1 => "icons/heading-1.svg",
                        2 => "icons/heading-2.svg",
                        3 => "icons/heading-3.svg",
                        _ => "icons/heading-4.svg",
                    };
                    let item = CommandItem::new()
                        .label(title)
                        .icon(lucide_icon(icon_path))
                        .keywords([format!("h{}", h.level)]);
                    (item, PaletteAction::JumpHeading(h.block_index))
                })
                .collect();
            sections.push((locale.text("cmd_group_headings").to_string(), items));
        }

        // Group 2: Workspace & Recent Files
        let mut seen_paths = HashSet::new();
        let mut file_items = Vec::new();
        for entry in &self.file_entries {
            if !entry.is_dir && seen_paths.insert(entry.path.clone()) {
                file_items.push((
                    CommandItem::new()
                        .label(entry.name.clone())
                        .icon(lucide_icon("icons/file-text.svg")),
                    PaletteAction::OpenFile(entry.path.clone()),
                ));
            }
        }
        // 每条都要问一次磁盘文件还在不在，只看最近的几条
        for recent in self.prefs.recent_files.iter().take(12) {
            let p = PathBuf::from(recent);
            if p.is_file() && seen_paths.insert(p.clone()) {
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(recent)
                    .to_string();
                file_items.push((
                    CommandItem::new()
                        .label(name)
                        .icon(lucide_icon("icons/file-text.svg")),
                    PaletteAction::OpenFile(p),
                ));
            }
        }
        if !file_items.is_empty() {
            sections.push((locale.text("cmd_group_files").to_string(), file_items));
        }

        // Group 3: Editor Commands
        let actions: Vec<(CommandItem, PaletteAction)> = vec![
            (
                CommandItem::new()
                    .label(locale.text("home_title"))
                    .icon(lucide_icon("icons/house.svg"))
                    .keywords(["home", "zhuye", "shouye", "主页", "首页"]),
                PaletteAction::GoHome,
            ),
            (
                CommandItem::new()
                    .label(locale.text("settings_title"))
                    .icon(lucide_icon("icons/settings.svg"))
                    .keywords(["settings", "preferences", "shezhi", "设置", "偏好"]),
                PaletteAction::OpenSettings,
            ),
            (
                CommandItem::new()
                    .label(locale.text("btn_new"))
                    .icon(lucide_icon("icons/file-plus.svg"))
                    .keywords(["new", "xinjian"]),
                PaletteAction::NewFile,
            ),
            (
                CommandItem::new()
                    .label(locale.text("btn_open"))
                    .icon(lucide_icon("icons/folder-open.svg"))
                    .keywords(["open", "dakai"]),
                PaletteAction::OpenDialog,
            ),
            (
                CommandItem::new()
                    .label(locale.text("btn_save"))
                    .icon(lucide_icon("icons/save.svg"))
                    .keywords(["save", "baocun"]),
                PaletteAction::Save,
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_save_as"))
                    .icon(lucide_icon("icons/save.svg"))
                    .keywords(["save as", "lingcunwei"]),
                PaletteAction::SaveAs,
            ),
            (
                CommandItem::new()
                    .label(locale.text("export_html"))
                    .icon(lucide_icon("icons/download.svg"))
                    .keywords(["export", "html", "daochu"]),
                PaletteAction::ExportHtml,
            ),
            (
                CommandItem::new()
                    .label(locale.text("export_pdf"))
                    .icon(lucide_icon("icons/file-down.svg"))
                    .keywords(["export", "pdf", "print", "daochu", "dayin"]),
                PaletteAction::ExportPdf,
            ),
            (
                CommandItem::new()
                    .label(locale.text("export_docx"))
                    .icon(lucide_icon("icons/file-text.svg"))
                    .keywords(["export", "word", "docx", "daochu", "wendang"]),
                PaletteAction::ExportDocx,
            ),
            (
                CommandItem::new()
                    .label(locale.text("home_try_sample"))
                    .icon(lucide_icon("icons/sparkles.svg"))
                    .keywords(["sample", "guide", "syntax", "help", "shili", "yufa", "jiaocheng"]),
                PaletteAction::OpenSample,
            ),
            (
                CommandItem::new()
                    .label(locale.text("btn_find"))
                    .icon(lucide_icon("icons/search.svg"))
                    .keywords(["find", "replace", "chazhao"]),
                PaletteAction::ToggleFind,
            ),
            (
                CommandItem::new()
                    .label(locale.text("live_preview"))
                    .icon(lucide_icon("icons/sparkles.svg"))
                    .checked(self.mode == EditorViewMode::Wysiwyg),
                PaletteAction::SetMode(EditorViewMode::Wysiwyg),
            ),
            (
                CommandItem::new()
                    .label(locale.text("source_mode"))
                    .icon(lucide_icon("icons/code-xml.svg"))
                    .checked(self.mode == EditorViewMode::SourceCode),
                PaletteAction::SetMode(EditorViewMode::SourceCode),
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_toggle_sidebar"))
                    .icon(lucide_icon("icons/panel-left.svg"))
                    .checked(self.prefs.sidebar_open),
                PaletteAction::ToggleSidebar,
            ),
            (
                CommandItem::new()
                    .label(locale.text("menu_shortcuts"))
                    .icon(lucide_icon("icons/keyboard.svg"))
                    .keywords(["shortcut", "keymap", "hotkey", "keyboard", "快捷键", "帮助"])
                    .checked(self.shortcuts_open),
                PaletteAction::ToggleShortcuts,
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_toggle_focus"))
                    .icon(lucide_icon("icons/eye.svg"))
                    .checked(self.prefs.focus_mode),
                PaletteAction::ToggleFocus,
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_toggle_focus_mode"))
                    .icon(lucide_icon("icons/maximize-2.svg"))
                    .keywords(["focus", "zen", "distraction", "immersive", "zhuanzhu", "专注", "沉浸"])
                    .checked(self.immersive_kind() == Some(ImmersiveKind::Focus)),
                PaletteAction::ToggleFocusMode,
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_present_from_start"))
                    .icon(lucide_icon("icons/presentation.svg"))
                    .keywords(["present", "slides", "slideshow", "ppt", "yanshi", "演示", "放映", "幻灯片"]),
                PaletteAction::StartPresentation(false),
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_present_from_current"))
                    .icon(lucide_icon("icons/presentation.svg"))
                    .keywords(["present", "slides", "slideshow", "ppt", "yanshi", "演示", "放映", "幻灯片"]),
                PaletteAction::StartPresentation(true),
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_scratch_board"))
                    .icon(lucide_icon("icons/shapes.svg"))
                    .keywords(["whiteboard", "scratch", "draft", "sketch", "draw", "excalidraw", "baiban", "caogao", "白板", "草稿", "画图"]),
                PaletteAction::OpenScratchBoard,
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_voice_dictation"))
                    .icon(lucide_icon("icons/mic.svg"))
                    .keywords(["voice", "dictation", "speech", "mic", "asr", "yuyin", "tingxie", "语音", "听写", "语音输入"])
                    .checked(self.asr.is_dictating()),
                PaletteAction::ToggleVoiceDictation,
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_meeting_mode"))
                    .icon(lucide_icon("icons/headphones.svg"))
                    .keywords(["meeting", "conference", "transcript", "huiyi", "hy", "zhuzigao", "会议", "会议模式", "纪要", "逐字稿"])
                    .checked(self.in_meeting_mode()),
                PaletteAction::ToggleMeetingMode,
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_toggle_typewriter"))
                    .icon(lucide_icon("icons/type.svg"))
                    .checked(self.prefs.typewriter_mode),
                PaletteAction::ToggleTypewriter,
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_page_width_standard"))
                    .icon(lucide_icon("icons/move-horizontal.svg"))
                    .checked(self.prefs.page_width == storage::PageWidth::Standard),
                PaletteAction::SetPageWidth(storage::PageWidth::Standard),
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_page_width_wide"))
                    .icon(lucide_icon("icons/move-horizontal.svg"))
                    .checked(self.prefs.page_width == storage::PageWidth::Wide),
                PaletteAction::SetPageWidth(storage::PageWidth::Wide),
            ),
            (
                CommandItem::new()
                    .label(locale.text("cmd_page_width_full"))
                    .icon(lucide_icon("icons/move-horizontal.svg"))
                    .checked(self.prefs.page_width == storage::PageWidth::Full),
                PaletteAction::SetPageWidth(storage::PageWidth::Full),
            ),
            (
                CommandItem::new()
                    .label(locale.text("fmt_code_block"))
                    .icon(lucide_icon("icons/braces.svg")),
                PaletteAction::InsertCodeBlock,
            ),
            (
                CommandItem::new()
                    .label(locale.text("mermaid_tpl_flow"))
                    .icon(lucide_icon("icons/git-branch.svg")),
                PaletteAction::InsertMermaid,
            ),
            (
                CommandItem::new()
                    .label(locale.text("fmt_math_block"))
                    .icon(lucide_icon("icons/sigma.svg")),
                PaletteAction::InsertMathBlock,
            ),
            (
                CommandItem::new()
                    .label(locale.text("fmt_table"))
                    .icon(lucide_icon("icons/table.svg")),
                PaletteAction::InsertTable,
            ),
            (
                CommandItem::new()
                    .label(locale.text("alert_tip"))
                    .icon(lucide_icon("icons/lightbulb.svg")),
                PaletteAction::InsertAlert(AlertKind::Tip),
            ),
            (
                CommandItem::new()
                    .label(locale.text("fmt_divider"))
                    .icon(lucide_icon("icons/separator-horizontal.svg")),
                PaletteAction::InsertDivider,
            ),
        ];
        let mut actions = actions;
        // 保存过的文档才有历史
        if self.doc.file_path.is_some() {
            actions.push((
                CommandItem::new()
                    .label(locale.text("history_title"))
                    .icon(lucide_icon("icons/rotate-ccw-clock.svg"))
                    .keywords(["version history", "banbenlishi"]),
                PaletteAction::History,
            ));
        }
        if self.folder_root.is_some() {
            actions.push((
                CommandItem::new()
                    .label(locale.text("sync_open"))
                    .icon(lucide_icon("icons/folder-sync.svg"))
                    .keywords(["sync", "git", "webdav", "s3", "conflict", "tongbu", "chongtu"]),
                PaletteAction::Sync,
            ));
        }
        if !self.show_home && self.has_local_images() {
            actions.push((
                CommandItem::new()
                    .label(locale.text("cmd_upload_local_images"))
                    .icon(lucide_icon("icons/cloud-upload.svg"))
                    .keywords(["picgo", "upload images", "shangchuantupian"]),
                PaletteAction::UploadLocalImages,
            ));
        }
        // 右侧 AI 面板：允许 AI 工具连接时才有（顶栏图标只在用到 AI 时出现，这里随时能开）
        if self.prefs.agent_enabled {
            actions.push((
                CommandItem::new()
                    .label(locale.text("tip_agent_panel"))
                    .icon(lucide_icon("icons/panel-right.svg"))
                    .keywords(["ai", "agent", "mcp", "claude", "codex", "panel", "mianban"])
                    .checked(self.agent_panel_open()),
                PaletteAction::ToggleAgentPanel,
            ));
        }
        sections.push((locale.text("cmd_group_actions").to_string(), actions));

        let action_matrix: Rc<Vec<Vec<PaletteAction>>> = Rc::new(
            sections
                .iter()
                .map(|(_, items)| items.iter().map(|(_, a)| a.clone()).collect())
                .collect(),
        );
        let group_specs: Rc<Vec<(String, Vec<CommandItem>)>> = Rc::new(
            sections
                .into_iter()
                .map(|(title, items)| (title, items.into_iter().map(|(it, _)| it).collect()))
                .collect(),
        );

        self.overlay.command_palette = Some(CommandPaletteOverlay {
            group_specs,
            action_matrix,
        });
        let cmd = self.command_state.clone();
        window.defer(cx, move |window, cx| {
            cmd.update(cx, |s, cx| s.focus(window, cx));
        });
        cx.notify();
    }

    pub(in crate::workspace) fn close_command_palette(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prev) = self.overlay.command_palette.take() else {
            return;
        };
        self.overlay.exiting_command_palette = Some(prev);
        if restore_focus {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    /// 渲染以编辑器区域居中定位的命令面板浮层：
    /// 无论侧边栏是否展开或拖动到任意宽度，弹窗均严格相对右侧编辑主面板居中（主页则相对右侧文档区居中）。
    pub(in crate::workspace) fn render_command_palette_overlay(
        &mut self,
        pal: Palette,
        sidebar_outer_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let presence = motion::overlay_presence(
            "cmd-palette-presence",
            self.overlay.command_palette.is_some(),
            window,
            cx,
        );
        if !presence.visible() {
            self.overlay.exiting_command_palette = None;
            return None;
        }
        let overlay = self
            .overlay
            .command_palette
            .as_ref()
            .or(self.overlay.exiting_command_palette.as_ref())?;
        let locale = Self::locale(cx);
        let dark = theme::is_dark(cx);
        let is_zh = locale == Locale::Chinese;
        let cmd_state = self.command_state.clone();
        let group_specs = overlay.group_specs.clone();
        let action_matrix = overlay.action_matrix.clone();
        let weak_confirm = cx.entity().downgrade();
        let weak_cancel = cx.entity().downgrade();

        let mut palette = Command::new(&cmd_state)
            .bordered(false)
            .highlight_matches(true)
            .max_h(px(360.))
            .rounded(px(11.))
            .placeholder(locale.text("cmd_placeholder"))
            .empty(move |_, _, cx| {
                div()
                    .py_8()
                    .text_sm()
                    .text_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(locale.text("cmd_empty"))
            })
            .footer(move |_, _, _| {
                let kbd_hint = |spec: &'static str| {
                    Kbd::new(Keystroke::parse(spec).unwrap_or_default())
                        .outline()
                        .text_size(px(10.5))
                };
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px(px(12.))
                    .py(px(7.))
                    .rounded_b(px(11.))
                    .border_t_1()
                    .border_color(pal.subtle_border)
                    .text_size(px(11.5))
                    .text_color(pal.text_dimmed)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(kbd_hint("up"))
                                    .child(kbd_hint("down"))
                                    .child(if is_zh { "选择" } else { "Navigate" }),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(kbd_hint("enter"))
                                    .child(if is_zh { "执行" } else { "Run" }),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(4.))
                            .child(kbd_hint("escape"))
                            .child(if is_zh { "关闭" } else { "Close" }),
                    )
            })
            .on_confirm(move |index: IndexPath, window, cx| {
                let act = action_matrix
                    .get(index.section)
                    .and_then(|sec| sec.get(index.row))
                    .cloned();
                let _ = weak_confirm.update(cx, |this, cx| {
                    this.close_command_palette(false, window, cx);
                    if let Some(act) = act {
                        this.run_palette_action(act, window, cx);
                    }
                });
            })
            .on_cancel(move |window, cx| {
                let _ = weak_cancel.update(cx, |this, cx| {
                    this.close_command_palette(true, window, cx);
                });
            });

        for (ix, (title, items)) in group_specs.iter().enumerate() {
            if ix > 0 {
                palette = palette.separator();
            }
            let mut grp = CommandGroup::new().label(title.clone());
            for it in items {
                grp = grp.item(it.clone());
            }
            palette = palette.group(grp);
        }

        let card = presence.apply(
            theme::overlay_card(cx)
                .w(px(540.))
                .max_w_full()
                .overflow_hidden()
                .when(presence.open, |d| {
                    d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                })
                .child(palette),
            motion::PopoverDirection::Down(14.0),
        );

        let scrim_base = Hsla::from(rgba(if dark { 0x0000004d } else { 0x0f172a1c }));
        let scrim = scrim_base.opacity(scrim_base.a * presence.scrim_opacity());
        let left_offset = if self.show_home {
            232.0 + theme::GAP
        } else {
            sidebar_outer_w
        };

        let content = h_flex()
            .size_full()
            .px(px(theme::GAP))
            .pb(px(theme::GAP))
            .when(left_offset > 0.5, |row| {
                row.child(div().flex_none().w(px(left_offset)))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .justify_center()
                    .items_start()
                    .pt(px(64.))
                    .px(px(16.))
                    .child(card),
            );

        let backdrop = div()
            .id("cmd-palette-backdrop")
            .absolute()
            .top(px(38.))
            .left_0()
            .right_0()
            .bottom_0()
            .bg(scrim)
            .child(content);

        // 退场淡出期间不拦截鼠标/键盘事件，立即归还编辑区交互权
        if presence.open {
            Some(
                backdrop
                    .track_focus(&self.cmd_palette_focus)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_command_palette(true, window, cx);
                        }),
                    )
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                        let key = ev.keystroke.key.as_str();
                        let ctrl = ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform;
                        if key == "escape" || (ctrl && !ev.keystroke.modifiers.alt && key == "p") {
                            this.close_command_palette(true, window, cx);
                        }
                        cx.stop_propagation();
                    }))
                    .focus_trap("cmd-palette-trap", &self.cmd_palette_focus)
                    .into_any_element(),
            )
        } else {
            Some(backdrop.into_any_element())
        }
    }

    pub(in crate::workspace) fn run_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PaletteAction::GoHome => self.toggle_home_page(true, window, cx),
            PaletteAction::OpenSettings => self.open_settings_page(None, window, cx),
            PaletteAction::JumpHeading(idx) => {
                self.show_editor_area(window, cx);
                self.jump_to_outline_block(idx, window, cx);
            }
            PaletteAction::OpenFile(path) => {
                self.open_file_from_path(path.clone(), window, cx);
            }
            PaletteAction::NewFile => {
                self.new_file_immediate(window, cx);
            }
            PaletteAction::OpenDialog => self.open_file_dialog(window, cx),
            PaletteAction::Save => self.save_file(false, false, window, cx),
            PaletteAction::SaveAs => self.save_file(true, false, window, cx),
            PaletteAction::History => self.open_history(window, cx),
            PaletteAction::Sync => self.open_sync(None, window, cx),
            PaletteAction::UploadLocalImages => self.upload_all_local_images(window, cx),
            PaletteAction::ExportHtml => self.export_html(window, cx),
            PaletteAction::ExportPdf => self.export_pdf(window, cx),
            PaletteAction::ExportDocx => self.export_docx(window, cx),
            PaletteAction::OpenSample => self.open_welcome_sample(window, cx),
            PaletteAction::ToggleFind => {
                self.show_editor_area(window, cx);
                self.toggle_find_bar(window, cx);
            }
            PaletteAction::SetMode(m) => {
                self.show_editor_area(window, cx);
                self.set_mode(m, window, cx);
            }
            PaletteAction::ToggleSidebar => {
                let next = !self.prefs.sidebar_open;
                self.set_sidebar_open(next, cx);
            }
            PaletteAction::ToggleShortcuts => {
                let next = !self.shortcuts_open;
                self.set_shortcuts_open(next, window, cx);
            }
            PaletteAction::ToggleAgentPanel => {
                let next = !self.agent_panel_open();
                self.set_agent_panel_open(next, window, cx);
            }
            PaletteAction::ToggleFocus => {
                self.prefs.focus_mode = !self.prefs.focus_mode;
                storage::save_prefs(&self.prefs);
                cx.notify();
            }
            PaletteAction::OpenScratchBoard => self.open_scratch_whiteboard(window, cx),
            PaletteAction::ToggleVoiceDictation => self.toggle_dictation(window, cx),
            PaletteAction::ToggleMeetingMode => self.toggle_meeting_mode(window, cx),
            // 没有打开的文档时进不了专注模式，也就别从主页切走
            PaletteAction::ToggleFocusMode if !self.tabs.is_empty() => {
                self.show_editor_area(window, cx);
                self.toggle_immersive(ImmersiveKind::Focus, window, cx);
            }
            PaletteAction::ToggleFocusMode => {}
            PaletteAction::StartPresentation(from_current) if !self.tabs.is_empty() => {
                self.show_editor_area(window, cx);
                self.start_presentation(from_current, window, cx);
            }
            PaletteAction::StartPresentation(_) => {}
            PaletteAction::ToggleTypewriter => {
                self.prefs.typewriter_mode = !self.prefs.typewriter_mode;
                storage::save_prefs(&self.prefs);
                self.ensure_caret_visible(cx);
                cx.notify();
            }
            PaletteAction::SetPageWidth(w) => self.set_page_width(w, cx),
            PaletteAction::InsertCodeBlock => {
                self.show_editor_area(window, cx);
                self.insert_code_block(window, cx);
            }
            PaletteAction::InsertMermaid => {
                self.show_editor_area(window, cx);
                self.insert_mermaid(window, cx);
            }
            PaletteAction::InsertMathBlock => {
                self.show_editor_area(window, cx);
                self.insert_math_block(window, cx);
            }
            PaletteAction::InsertTable => {
                self.show_editor_area(window, cx);
                self.open_table_dialog(window, cx);
            }
            PaletteAction::InsertAlert(k) => {
                self.show_editor_area(window, cx);
                self.insert_alert(k, window, cx);
            }
            PaletteAction::InsertDivider => {
                self.show_editor_area(window, cx);
                self.insert_divider(window, cx);
            }
        }
    }

}
