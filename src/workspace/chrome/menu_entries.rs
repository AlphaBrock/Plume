//! 各处下拉按钮和右键菜单的内容（外观统一由 menu.rs 绘制）。

use std::path::PathBuf;

use gpui_kit::{App, rgb};

use crate::markdown::richtext::RichBlock;
use crate::markdown::style::AlertKind;
use crate::platform;
use crate::storage::home::HomeSort;
use crate::storage::{self, sidebar};
use crate::ui::theme;
use crate::workspace::chrome::menu::MenuEntry;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::mermaid_template_source;

impl MarkdownWorkspace {
    /// 格式栏“段落/标题”下拉，当前块类型打勾。
    pub(in crate::workspace) fn block_type_menu(&self, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let cur_level = match self.doc.blocks.get(self.current_block_index()) {
            Some(RichBlock::Heading { level, .. }) => Some(*level),
            Some(RichBlock::Paragraph { .. }) => Some(0),
            _ => None,
        };
        let choices: [(&'static str, &'static str, u8); 7] = [
            (locale.text("blk_paragraph"), "icons/pilcrow.svg", 0),
            (locale.text("blk_h1"), "icons/heading-1.svg", 1),
            (locale.text("blk_h2"), "icons/heading-2.svg", 2),
            (locale.text("blk_h3"), "icons/heading-3.svg", 3),
            (locale.text("blk_h4"), "icons/heading-4.svg", 4),
            (locale.text("blk_h5"), "icons/heading-5.svg", 5),
            (locale.text("blk_h6"), "icons/heading-6.svg", 6),
        ];
        choices
            .into_iter()
            .map(|(label, icon, level)| {
                MenuEntry::item(label, move |this, window, cx| {
                    let idx = this.current_block_index();
                    this.doc.set_heading_level(idx, level);
                    window.focus(&this.focus_handle, cx);
                })
                .icon(icon, None)
                .checked(cur_level == Some(level))
            })
            .collect()
    }

    /// 格式栏高亮块下拉。
    pub(in crate::workspace) fn toolbar_alert_menu(&self, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let dark = theme::is_dark(cx);
        let mut entries = vec![MenuEntry::label(locale.text("fmt_alert"))];
        for kind in AlertKind::ALL {
            let (accent, _) = kind.colors(dark);
            entries.push(
                MenuEntry::item(kind.localized_label(locale), move |this, window, cx| {
                    this.insert_alert(kind, window, cx)
                })
                .icon(kind.icon_path(), Some(accent)),
            );
        }
        entries.push(MenuEntry::separator());
        entries.push(
            MenuEntry::item(locale.text("slash_callout_emoji"), |this, window, cx| {
                this.insert_custom_emoji_callout(window, cx)
            })
            .icon("icons/sparkles.svg", Some(rgb(0xf97316).into())),
        );
        entries
    }

    /// 格式栏图片/视频下拉。
    pub(in crate::workspace) fn toolbar_media_menu(&self, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        vec![
            MenuEntry::item(locale.text("fmt_image_local"), |this, window, cx| {
                this.insert_image_dialog(window, cx)
            })
            .icon("icons/folder-open.svg", Some(rgb(0xf59e0b).into())),
            MenuEntry::item(locale.text("fmt_image_url"), |this, window, cx| {
                this.open_image_url_dialog(window, cx)
            })
            .icon("icons/globe.svg", Some(rgb(0x0ea5e9).into())),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("fmt_video_local"), |this, window, cx| {
                this.insert_video_dialog(window, cx)
            })
            .icon("icons/video.svg", Some(rgb(0x0ea5e9).into())),
        ]
    }

    /// 主页“文件库”页头的排序下拉，当前选项打勾。
    pub(in crate::workspace) fn home_sort_menu(&self, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let sort = self.prefs.home_sort;
        let desc = self.prefs.home_sort_desc;
        let save = |this: &mut Self| storage::save_prefs(&this.prefs);
        vec![
            MenuEntry::label(locale.text("home_sort_heading")),
            MenuEntry::item(locale.text("home_sort_modified"), move |this, _, _| {
                this.prefs.home_sort = HomeSort::Modified;
                save(this);
            })
            .icon("icons/clock.svg", None)
            .checked(sort == HomeSort::Modified),
            MenuEntry::item(locale.text("home_sort_name"), move |this, _, _| {
                this.prefs.home_sort = HomeSort::Name;
                save(this);
            })
            .icon("icons/arrow-down-wide-narrow.svg", None)
            .checked(sort == HomeSort::Name),
            MenuEntry::separator(),
            MenuEntry::label(locale.text("home_sort_order")),
            MenuEntry::item(locale.text("home_sort_desc"), move |this, _, _| {
                this.prefs.home_sort_desc = true;
                save(this);
            })
            .icon("icons/arrow-down.svg", None)
            .checked(desc),
            MenuEntry::item(locale.text("home_sort_asc"), move |this, _, _| {
                this.prefs.home_sort_desc = false;
                save(this);
            })
            .icon("icons/arrow-up.svg", None)
            .checked(!desc),
        ]
    }

    /// 主页左栏“工作区”旁边的“+”
    pub(in crate::workspace) fn home_add_menu(&self, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        vec![
            MenuEntry::item(locale.text("open_folder"), |this, window, cx| this.open_folder_dialog(window, cx))
                .icon("icons/folder-open.svg", None),
            MenuEntry::item(locale.text("home_open_doc"), |this, window, cx| this.open_file_dialog(window, cx))
                .icon("icons/file-text.svg", None),
        ]
    }

    /// 顶栏工作区名的下拉：已登记的工作区（当前的打勾）和“打开文件夹”。
    pub(in crate::workspace) fn workspace_switch_menu(&self, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let current = self.folder_root.clone();
        let mut entries: Vec<MenuEntry> = self
            .prefs
            .workspaces
            .iter()
            .map(|ws| {
                let path = PathBuf::from(ws);
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| ws.clone());
                let is_current = current
                    .as_deref()
                    .is_some_and(|c| sidebar::path_within(c, &path) && sidebar::path_within(&path, c));
                MenuEntry::item(name, move |this, _, cx| this.switch_workspace(path.clone(), cx))
                    .icon("icons/folder.svg", None)
                    .checked(is_current)
            })
            .collect();
        if !entries.is_empty() {
            entries.push(MenuEntry::separator());
        }
        entries.push(
            MenuEntry::item(locale.text("open_folder"), |this, window, cx| this.open_folder_dialog(window, cx))
                .icon("icons/folder-open.svg", None),
        );
        entries
    }

    /// 主页文档（卡片视图与列表视图共用）的右键菜单。
    pub(in crate::workspace) fn home_doc_menu(&self, path: PathBuf, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let (p_open, p_rename, p_dup, p_delete, p_reveal) = (
            path.clone(),
            path.clone(),
            path.clone(),
            path.clone(),
            path.clone(),
        );
        let p_copy = path.to_string_lossy().into_owned();
        let rel_copy = sidebar::relative_display_path(&path, self.folder_root.as_deref());
        let (pin_label, pin_icon) = if self.prefs.is_pinned(&path) {
            (locale.text("home_unpin"), "icons/pin-off.svg")
        } else {
            (locale.text("home_pin"), "icons/pin.svg")
        };
        let mut entries = vec![
            MenuEntry::item(locale.text("ctx_open_file"), move |this, window, cx| {
                this.open_file_from_path(p_open.clone(), window, cx);
            })
            .icon("icons/folder-open.svg", None),
            MenuEntry::item(pin_label, move |this, _, cx| this.toggle_home_pin(&path, cx))
                .icon(pin_icon, None),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("tree_rename"), move |this, window, cx| {
                this.rename_tree_entry(p_rename.clone(), window, cx);
            })
            .icon("icons/pencil.svg", None),
            MenuEntry::item(locale.text("tree_duplicate"), move |this, window, cx| {
                this.duplicate_tree_entry(p_dup.clone(), window, cx);
            })
            .icon("icons/copy-plus.svg", None),
            MenuEntry::item(locale.text("tree_delete"), move |this, window, cx| {
                this.delete_tree_entry(p_delete.clone(), window, cx);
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
        ];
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

    /// 主页左侧栏工作区条目的右键菜单。
    pub(in crate::workspace) fn home_workspace_menu(&self, path: PathBuf, key: String, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let (d1, d2, p_reveal) = (path.clone(), path.clone(), path.clone());
        let p_copy = path.to_string_lossy().into_owned();
        vec![
            MenuEntry::item(locale.text("tree_new_file"), move |this, window, cx| {
                this.new_file_in(d1.clone(), window, cx);
            })
            .icon("icons/file-plus.svg", None),
            MenuEntry::item(locale.text("tree_new_folder"), move |this, window, cx| {
                this.new_folder_in(d2.clone(), window, cx);
            })
            .icon("icons/folder-plus.svg", None),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("tree_reveal"), move |_, _, _| {
                platform::reveal_in_explorer(&p_reveal)
            })
            .icon("icons/external-link.svg", None),
            MenuEntry::item(locale.text("ctx_copy_path"), move |_, window, cx| {
                Self::copy_with_notice(p_copy.clone(), window, cx);
            })
            .icon("icons/copy.svg", None),
            MenuEntry::separator(),
            MenuEntry::item(locale.text("home_remove_workspace"), move |this, window, cx| {
                this.remove_workspace(&key, window, cx);
            })
            .icon("icons/x.svg", None)
            .danger(),
        ]
    }

    /// Mermaid 块“模板”下拉。
    pub(in crate::workspace) fn mermaid_template_menu(&self, block_id: u64, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let tpls = [
            ("flow", locale.text("mermaid_tpl_flow")),
            ("seq", locale.text("mermaid_tpl_seq")),
            ("state", locale.text("mermaid_tpl_state")),
            ("class", locale.text("mermaid_tpl_class")),
            ("er", locale.text("mermaid_tpl_er")),
        ];
        tpls.into_iter()
            .map(|(kind, label)| {
                MenuEntry::item(label, move |this, window, cx| {
                    let src = mermaid_template_source(kind).to_string();
                    this.doc.push_undo();
                    if let Some(RichBlock::CodeBlock { code, .. }) =
                        this.doc.blocks.iter_mut().find(|b| b.id() == block_id)
                    {
                        *code = src.clone();
                        this.doc.dirty = true;
                    }
                    if this.editing_mermaid_id == Some(block_id) {
                        this.with_sync_suppressed(|this| {
                            this.mermaid_input.update(cx, |s, cx| s.set_value(src, window, cx));
                        });
                    }
                })
                .icon("icons/git-branch.svg", Some(rgb(0x8b5cf6).into()))
            })
            .collect()
    }

    /// 高亮块左上角“类型”切换下拉，当前类型打勾。
    pub(in crate::workspace) fn alert_kind_menu(&self, block_id: u64, current: AlertKind, cx: &App) -> Vec<MenuEntry> {
        let locale = Self::locale(cx);
        let dark = theme::is_dark(cx);
        AlertKind::ALL
            .into_iter()
            .map(|kind| {
                let (accent, _) = kind.colors(dark);
                MenuEntry::item(kind.localized_label(locale), move |this, window, cx| {
                    if let Some(i) = this.doc.blocks.iter().position(|b| b.id() == block_id) {
                        this.doc.set_alert_kind(i, kind);
                    }
                    window.focus(&this.focus_handle, cx);
                })
                .icon(kind.icon_path(), Some(accent))
                .checked(kind == current)
            })
            .collect()
    }
}
