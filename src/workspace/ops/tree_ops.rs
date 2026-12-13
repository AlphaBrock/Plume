//! 侧栏工作区里的文件操作：新建文件/文件夹、重命名、移到回收站、在资源管理器中显示。
//! 操作完重新扫描目录树（沿用原来的展开状态）并定位到新的条目；涉及当前打开的文档时同步它的路径。


use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::{App, Context, ParentElement, Styled, Window, div, px};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{ActiveTheme, Icon, WindowExt, h_flex, v_flex};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;

use crate::{platform, storage};
use crate::storage::sidebar::{self, scan_tree_nodes};
use crate::ui::i18n::Locale;
use crate::ui::{motion, theme};
use crate::workspace::chrome::menu::MenuEntry;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{SidebarTab, action_button};

impl MarkdownWorkspace {
    /// 重新扫描当前工作区，完成后在目录树里定位到 `reveal`（如果给了）。
    pub(in crate::workspace) fn refresh_workspace_tree(&mut self, reveal: Option<PathBuf>, cx: &mut Context<Self>) {
        // 处于主页时立即并行刷新主页快照（不等 8 层递归目录树扫完再触发，也不受 folder_root 并发切换影响）；
        // 处于编辑模式时仅置脏标记，行为与原逻辑一致。
        self.mark_home_dirty_or_refresh(cx);
        let Some(root) = self.folder_root.clone() else {
            cx.notify();
            return;
        };
        cx.spawn(async move |this, cx| {
            let (entries, nodes) = cx
                .background_spawn({
                    let root = root.clone();
                    async move {
                        let nodes = scan_tree_nodes(&root);
                        let entries = sidebar::tree_nodes_to_file_entries(&nodes);
                        (entries, nodes)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this
                    .folder_root
                    .as_deref()
                    .is_some_and(|cur| sidebar::same_path(cur, &root))
                {
                    return;
                }
                this.sync_folder_views(root, entries, nodes, false, cx);
                if let Some(path) = reveal {
                    this.reveal_in_tree(&path, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 弹窗里显示的位置：相对工作区根目录的路径，根目录本身（或非当前工作区）显示它自己的名字。
    fn tree_location_label(&self, dir: &Path) -> String {
        if let Some(root) = self.folder_root.as_deref()
            && sidebar::path_within(dir, root)
        {
            if let Some(rel) = sidebar::relative_display_path(dir, Some(root)) {
                return rel.replace('/', " / ");
            }
            if let Some(name) = root.file_name() {
                return name.to_string_lossy().into_owned();
            }
        }
        dir.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.to_string_lossy().into_owned())
    }

    fn name_error_text(locale: Locale, err: sidebar::NameError) -> String {
        match err {
            sidebar::NameError::Empty => locale.text("tree_name_empty").to_string(),
            sidebar::NameError::Invalid => locale.text("tree_name_invalid").to_string(),
        }
    }

    fn io_error_text(locale: Locale, err: &std::io::Error) -> String {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            locale.text("tree_name_exists").to_string()
        } else {
            locale.format("error_notice", "error", err)
        }
    }

    /// 打开名称/删除弹窗前设置回退焦点：在侧栏文件树内操作时还给文件树（便于连续键控管理），否则还给工作区。
    fn restore_tree_or_workspace_focus(&self, window: &mut Window, cx: &mut App) {
        if !self.show_home
            && self.prefs.sidebar_open
            && self.sidebar_tab == SidebarTab::Files
            && !self.file_entries.is_empty()
        {
            self.file_tree_state.update(cx, |s, cx| s.focus(window, cx));
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// 输入名字的小弹窗。`on_ok` 返回错误文字时弹窗不关，提示错误让用户改。
    #[allow(clippy::too_many_arguments)]
    fn open_name_dialog(
        &mut self,
        title: &'static str,
        location: Option<String>,
        initial: String,
        ok_text: &'static str,
        on_ok: impl Fn(&mut Self, &str, &mut Window, &mut Context<Self>) -> Result<(), String> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        let pal = theme::palette(cx);
        let select_initial = !initial.is_empty();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
        let focus_guard = Rc::new(Cell::new(true));
        let shake_epoch = Rc::new(Cell::new(0u64));
        let err_msg: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let weak = cx.entity().downgrade();
        let on_ok = Rc::new(on_ok);
        // 对话框关掉时把焦点还给打开前的元素；那多半是已经关掉的右键菜单，焦点会落空、
        // Ctrl+Tab / Ctrl+W 收不到。所以先把焦点放回工作区或文件树再开
        self.restore_tree_or_workspace_focus(window, cx);
        window.open_dialog(cx, move |dialog, window, cx| {
            if focus_guard.replace(false) {
                let input = input.clone();
                window.defer(cx, move |window, cx| {
                    input.update(cx, |s, cx| {
                        s.focus(window, cx);
                        if select_initial {
                            s.select_all(window, cx);
                        }
                    });
                });
            }
            let input_ok = input.clone();
            let weak_ok = weak.clone();
            let on_ok = on_ok.clone();
            let shake_submit = shake_epoch.clone();
            let err_submit = err_msg.clone();
            // 回车和“确定”按钮走同一段：成功返回 true 关窗，名字不对就触发水平轻颤 + 行内红字提示
            let submit: crate::workspace::chrome::dialogs::SubmitFn = Rc::new(move |window, cx| {
                let name = input_ok.read(cx).value().to_string();
                match weak_ok.update(cx, |this, cx| on_ok(this, &name, window, cx)) {
                    Ok(Err(msg)) => {
                        shake_submit.set(shake_submit.get().wrapping_add(1));
                        *err_submit.borrow_mut() = Some(msg);
                        input_ok.update(cx, |s, cx| s.focus(window, cx));
                        window.refresh();
                        false
                    }
                    _ => true,
                }
            });
            let submit_enter = submit.clone();
            let cur_shake = shake_epoch.get();
            let shake_x = motion::shake_offset_px("tree-name-shake", cur_shake, window, cx);
            let cur_err = err_msg.borrow().clone();
            let danger_c = cx.theme().danger;
            dialog
                .entrance(gpui_kit::component::dialog::DialogEntrance::FadeSlide)
                .centered()
                .w(px(400.))
                .title(title)
                .child(
                    v_flex()
                        .gap_2()
                        .when_some(location.clone(), |d, loc| {
                            d.child(
                                h_flex()
                                    .gap(px(6.))
                                    .items_center()
                                    .min_w_0()
                                    .text_size(px(12.5))
                                    .text_color(pal.text_muted)
                                    .child(
                                        Icon::default()
                                            .path("icons/folder.svg")
                                            .size(px(13.))
                                            .flex_shrink_0()
                                            .text_color(pal.text_muted),
                                    )
                                    .child(div().min_w_0().truncate().child(loc)),
                            )
                        })
                        .child(motion::offset(
                            shake_x,
                            0.0,
                            div().w_full().child(Input::new(&input)),
                        ))
                        .when_some(cur_err, |d, msg| {
                            d.child(motion::animate_popover_dir(
                                div()
                                    .text_xs()
                                    .text_color(danger_c)
                                    .child(msg),
                                ("tree-name-err", cur_shake),
                                motion::PopoverDirection::Down(4.0),
                            ))
                        }),
                )
                .footer(Self::dialog_action_footer(
                    "tree-name-dlg",
                    locale.text("cancel"),
                    ok_text,
                    false,
                    submit,
                ))
                .on_ok(move |_, window, cx| submit_enter(window, cx))
        });
    }

    /// 返回侧栏文件树当前选中的条目路径与是否为文件夹。
    pub(in crate::workspace) fn selected_tree_entry(&self, cx: &App) -> Option<(PathBuf, bool)> {
        let id = self.file_tree_state.read(cx).selected_item()?.id.clone();
        if let Some(dir) = id.strip_prefix("dir:") {
            Some((PathBuf::from(dir), true))
        } else {
            id.strip_prefix("file:")
                .map(|f| (PathBuf::from(f), false))
        }
    }

    /// 打开侧栏文件树并将焦点移入目录树（`Ctrl+Shift+E`）。
    pub(in crate::workspace) fn focus_file_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_sidebar_open(true, cx);
        if self.sidebar_tab != SidebarTab::Files {
            self.sidebar_tab = SidebarTab::Files;
            self.sidebar_tab_anim_epoch = self.sidebar_tab_anim_epoch.wrapping_add(1);
        }
        if self.file_tree_state.read(cx).selected_item().is_none() {
            let active = self.doc.file_path.as_ref().and_then(|p| {
                self.folder_root
                    .as_deref()
                    .is_some_and(|r| sidebar::path_within(p, r))
                    .then(|| p.clone())
            });
            if let Some(path) = active {
                self.reveal_in_tree(&path, cx);
            } else if !self.file_entries.is_empty() {
                self.file_tree_state
                    .update(cx, |state, cx| state.set_selected_index(Some(0), cx));
            }
        }
        if !self.file_entries.is_empty() {
            self.file_tree_state.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// 计算侧栏顶栏「新建文件/新建文件夹」的智能落点：
    /// 优先落到目录树当前选中的文件夹，或当前选中文件所在的父目录；未选中则落到工作区根目录。
    pub(in crate::workspace) fn selected_tree_target_dir(&self, cx: &App) -> Option<PathBuf> {
        let root = self.folder_root.clone()?;
        let candidate = self.selected_tree_entry(cx).and_then(|(path, is_dir)| {
            if is_dir {
                Some(path)
            } else {
                path.parent().map(Path::to_path_buf)
            }
        });
        Some(
            candidate
                .filter(|p| p.is_dir() && sidebar::path_within(p, &root))
                .unwrap_or(root),
        )
    }

    /// 一键折叠文件树中所有目录（零磁盘 IO）。
    pub(in crate::workspace) fn collapse_all_tree_folders(&mut self, cx: &mut Context<Self>) {
        let roots: Vec<_> = {
            let state = self.file_tree_state.read(cx);
            (0..)
                .map_while(|ix| state.entry(ix))
                .filter(|entry| entry.depth() == 0)
                .map(|entry| entry.item().clone())
                .collect()
        };
        let collapsed = sidebar::collapse_tree_items(&roots);
        self.file_tree_state
            .update(cx, |state, cx| state.set_items(collapsed, cx));
        cx.notify();
    }

    /// 在侧栏文件树中定位并高亮当前打开的文档（若侧栏收起或在大纲页则自动切到文件页）。
    pub(in crate::workspace) fn locate_path_in_sidebar(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.folder_root.as_deref().is_none_or(|r| !sidebar::path_within(path, r)) {
            return;
        }
        self.set_sidebar_open(true, cx);
        if self.sidebar_tab != SidebarTab::Files {
            self.sidebar_tab = SidebarTab::Files;
            self.sidebar_tab_anim_epoch = self.sidebar_tab_anim_epoch.wrapping_add(1);
        }
        self.reveal_in_tree(path, cx);
        cx.notify();
    }

    /// 拖拽移动文件或文件夹到目标目录，并同步所有已打开标签、最近文件与工作区路径。
    pub(in crate::workspace) fn move_tree_entry(
        &mut self,
        src: PathBuf,
        target_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        match sidebar::move_entry(&src, &target_dir) {
            Ok(target) if target != src => {
                self.after_entry_moved(&src, &target, cx);
                self.refresh_workspace_tree(Some(target), cx);
            }
            Ok(_) => {}
            Err(err) => {
                let msg = if err.kind() == std::io::ErrorKind::InvalidInput {
                    locale.text("tree_move_into_self").to_string()
                } else {
                    Self::io_error_text(locale, &err)
                };
                window.push_notification(Notification::error(msg), cx);
            }
        }
    }

    /// 工作区标题栏/空白处右键菜单（新建文件/文件夹、在资源管理器中显示、复制路径、刷新）。
    pub(in crate::workspace) fn tree_root_menu(&self, root: PathBuf, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let (r1, r2, r3) = (root.clone(), root.clone(), root.clone());
        let p_copy = root.to_string_lossy().into_owned();
        vec![
            MenuEntry::item(locale.text("tree_new_file"), move |this, window, cx| {
                this.new_file_in(r1.clone(), window, cx)
            })
            .icon("icons/file-plus.svg", None),
            MenuEntry::item(locale.text("tree_new_folder"), move |this, window, cx| {
                this.new_folder_in(r2.clone(), window, cx)
            })
            .icon("icons/folder-plus.svg", None),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("tree_reveal"), move |_, _, _| {
                platform::reveal_in_explorer(&r3)
            })
            .icon("icons/external-link.svg", None),
            MenuEntry::item(locale.text("ctx_copy_path"), move |_, window, cx| {
                Self::copy_with_notice(p_copy.clone(), window, cx);
            })
            .icon("icons/copy.svg", None),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("tree_collapse_all"), |this, _, cx| {
                this.collapse_all_tree_folders(cx);
            })
            .icon("icons/chevrons-down-up.svg", None),
        ]
    }

    /// 目录树条目的右键菜单。对着文件右键时“新建”放在它所在的文件夹里。
    pub(in crate::workspace) fn tree_entry_menu(&self, path: PathBuf, is_dir: bool, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let dir = if is_dir {
            path.clone()
        } else {
            path.parent().map(Path::to_path_buf).unwrap_or_else(|| path.clone())
        };
        let mut entries = Vec::new();
        if !is_dir {
            let p = path.clone();
            entries.push(
                MenuEntry::item(locale.text("ctx_open_file"), move |this, window, cx| {
                    let p = p.clone();
                    this.open_file_from_path(p.clone(), window, cx);
                })
                .icon("icons/folder-open.svg", None),
            );
            entries.push(MenuEntry::separator());
        }
        let (d1, d2) = (dir.clone(), dir);
        let (p_rename, p_delete, p_reveal) = (path.clone(), path.clone(), path.clone());
        let p_copy = path.to_string_lossy().into_owned();
        let rel_copy = sidebar::relative_display_path(&path, self.folder_root.as_deref());
        entries.extend([
            MenuEntry::item(locale.text("tree_new_file"), move |this, window, cx| {
                this.new_file_in(d1.clone(), window, cx)
            })
            .icon("icons/file-plus.svg", None),
            MenuEntry::item(locale.text("tree_new_folder"), move |this, window, cx| {
                this.new_folder_in(d2.clone(), window, cx)
            })
            .icon("icons/folder-plus.svg", None),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("tree_rename"), move |this, window, cx| {
                this.rename_tree_entry(p_rename.clone(), window, cx)
            })
            .icon("icons/pencil.svg", None),
        ]);
        if !is_dir {
            let p_dup = path.clone();
            entries.push(
                MenuEntry::item(locale.text("tree_duplicate"), move |this, window, cx| {
                    this.duplicate_tree_entry(p_dup.clone(), window, cx)
                })
                .icon("icons/copy-plus.svg", None),
            );
        }
        entries.extend([
            MenuEntry::item(locale.text("tree_delete"), move |this, window, cx| {
                this.delete_tree_entry(p_delete.clone(), window, cx)
            })
            .icon("icons/trash.svg", None)
            .danger(),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("tree_reveal"), move |_, _, _| {
                platform::reveal_in_explorer(&p_reveal)
            })
            .icon("icons/external-link.svg", None),
            MenuEntry::item(locale.text("ctx_copy_path"), move |_, window, cx| {
                Self::copy_with_notice(p_copy.clone(), window, cx);
            })
            .icon("icons/copy.svg", None),
        ]);
        if let Some(rel) = rel_copy {
            entries.push(
                MenuEntry::item(locale.text("ctx_copy_rel_path"), move |_, window, cx| {
                    Self::copy_with_notice(rel.clone(), window, cx);
                })
                .icon("icons/copy.svg", None),
            );
        }
        entries
    }

    /// 在 `dir` 里新建 Markdown 文件，建好后打开它。
    pub(in crate::workspace) fn new_file_in(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let location = Some(self.tree_location_label(&dir));
        self.open_name_dialog(
            locale.text("tree_new_file"),
            location,
            String::new(),
            locale.text("tree_create"),
            move |this, raw, window, cx| {
                let locale = Self::locale(cx);
                sidebar::validate_entry_name(raw).map_err(|e| Self::name_error_text(locale, e))?;
                let path = sidebar::create_markdown_file(&dir, raw).map_err(|e| Self::io_error_text(locale, &e))?;
                if this.show_home {
                    this.align_home_to_dir(&dir, cx);
                }
                this.refresh_workspace_tree(Some(path.clone()), cx);
                // 等这个弹窗关掉再打开文件（当前文档有改动时还会弹“是否保存”）
                cx.defer_in(window, move |this, window, cx| {
                    let path = path.clone();
                    this.open_file_from_path(path.clone(), window, cx);
                });
                Ok(())
            },
            window,
            cx,
        );
    }

    /// 在 `dir` 里新建文件夹。
    pub(in crate::workspace) fn new_folder_in(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let location = Some(self.tree_location_label(&dir));
        self.open_name_dialog(
            locale.text("tree_new_folder"),
            location,
            String::new(),
            locale.text("tree_create"),
            move |this, raw, _, cx| {
                let locale = Self::locale(cx);
                sidebar::validate_entry_name(raw).map_err(|e| Self::name_error_text(locale, e))?;
                let path = sidebar::create_folder(&dir, raw).map_err(|e| Self::io_error_text(locale, &e))?;
                if this.show_home {
                    this.align_home_to_dir(&dir, cx);
                }
                this.refresh_workspace_tree(Some(path), cx);
                Ok(())
            },
            window,
            cx,
        );
    }

    /// 重命名文件或文件夹。文件没写扩展名时沿用原来的，免得改完从目录树里消失。
    pub(in crate::workspace) fn rename_tree_entry(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let is_dir = path.is_dir();
        let current = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let old_ext = path
            .extension()
            .filter(|_| !is_dir)
            .map(|e| e.to_string_lossy().into_owned());
        self.open_name_dialog(
            locale.text("tree_rename"),
            None,
            current,
            locale.text("tree_rename"),
            move |this, raw, _, cx| {
                let locale = Self::locale(cx);
                let mut name = sidebar::validate_entry_name(raw).map_err(|e| Self::name_error_text(locale, e))?;
                if let Some(ext) = &old_ext
                    && Path::new(&name).extension().is_none()
                {
                    name = format!("{name}.{ext}");
                }
                let target = sidebar::rename_entry(&path, &name).map_err(|e| Self::io_error_text(locale, &e))?;
                this.after_entry_moved(&path, &target, cx);
                this.refresh_workspace_tree(Some(target), cx);
                Ok(())
            },
            window,
            cx,
        );
    }

    /// 文件或文件夹改名后，把指向它（或它里面）的路径都换成新位置：当前文档、最近文件、已登记的工作区。
    fn after_entry_moved(&mut self, old: &Path, new: &Path, cx: &App) {
        // 所有标签（含当前标签）的路径和按路径存的恢复数据一起挪到新位置
        self.remap_tab_paths(old, new, cx);
        self.save_session();
        let remap = |s: &mut String| {
            if let Some(p) = sidebar::remap_moved_path(Path::new(s.as_str()), old, new) {
                *s = p.to_string_lossy().into_owned();
            }
        };
        self.prefs.recent_files.iter_mut().for_each(remap);
        self.prefs.workspaces.iter_mut().for_each(remap);
        if let Some(last) = self.prefs.last_folder.as_mut() {
            remap(last);
        }
        if let Some(moved) = self
            .home.browse_dir
            .as_deref()
            .and_then(|d| sidebar::remap_moved_path(d, old, new))
        {
            self.home.browse_dir = Some(moved);
        }
        storage::save_prefs(&self.prefs);
    }

    /// 复制文件副本（自动编号、绝不覆盖），刷新目录树/主页并定位到新副本。
    pub(in crate::workspace) fn duplicate_tree_entry(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        match sidebar::duplicate_file(&path, locale.text("tree_copy_suffix")) {
            Ok(copied) => {
                let name = copied
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.refresh_workspace_tree(Some(copied), cx);
                window.push_notification(
                    Notification::success(locale.format("tree_duplicated_notice", "name", &name)),
                    cx,
                );
            }
            Err(err) => {
                window.push_notification(Notification::error(Self::io_error_text(locale, &err)), cx);
            }
        }
    }

    /// 确认后把文件或文件夹移到回收站（使用统一的确认对话框）。
    pub(in crate::workspace) fn delete_tree_entry(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let is_dir = path.is_dir();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let title = locale.format("tree_delete_title", "name", &name);
        let desc = if is_dir {
            locale.text("tree_delete_folder_desc")
        } else {
            locale.text("tree_delete_file_desc")
        };
        let weak = cx.entity().downgrade();
        // 同 open_name_dialog：先把焦点放回工作区或文件树，关掉确认框后快捷键还能用
        self.restore_tree_or_workspace_focus(window, cx);
        Self::open_confirm_alert_dialog(
            title,
            desc,
            move |footer, _, _| {
                let weak_ok = weak.clone();
                let path = path.clone();
                footer
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        action_button("tree-del-cancel")
                            .outline()
                            .label(locale.text("cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        action_button("tree-del-ok")
                            .danger()
                            .label(locale.text("tree_delete_ok"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                let _ = weak_ok.update(cx, |this, cx| {
                                    this.trash_tree_entry(&path, window, cx)
                                });
                            }),
                    )
            },
            window,
            cx,
        );
    }

    fn trash_tree_entry(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        if let Err(err) = platform::move_to_recycle_bin(path) {
            let msg = locale.format("error_notice", "error", &err);
            window.push_notification(Notification::error(msg), cx);
            return;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let open_inside = self
            .doc
            .file_path
            .as_deref()
            .is_some_and(|cur| sidebar::path_within(cur, path));
        // 打开着的相关文档（包括正在编辑的）变成未保存、标签保留原名划掉，保存时重新选位置
        self.detach_deleted_tabs(path, cx);
        if open_inside {
            window.push_notification(Notification::warning(locale.text("tree_deleted_open_notice")), cx);
        } else {
            window.push_notification(
                Notification::success(locale.format("tree_deleted_notice", "name", &name)),
                cx,
            );
        }
        self.save_session();
        let gone = |s: &String| sidebar::path_within(Path::new(s), path);
        self.prefs.recent_files.retain(|s| !gone(s));
        self.prefs.workspaces.retain(|s| !gone(s));
        storage::save_prefs(&self.prefs);
        self.refresh_workspace_tree(None, cx);
        cx.notify();
    }
}
