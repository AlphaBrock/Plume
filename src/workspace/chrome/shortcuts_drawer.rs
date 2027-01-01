//! 右侧「快捷键」速查抽屉：
//! - 从顶栏右侧 `…` 更多菜单底部入口、命令面板或 `Ctrl+Shift+/` 展开/收起
//! - 与左侧边栏统一采用 MicaAlt 圆角浮卡、35px 顶栏基线与平滑宽幅缓动，非模态不阻塞边看边练
//! - 平时只展开一组，打开时是眼下用得上的那组；搜索时在全部分组里找

use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Icon, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::*;

use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, PANEL_HEADER_BTN_SIZE, PANEL_HEADER_HEIGHT, SettingsPage};

pub(in crate::workspace) const SHORTCUTS_DRAWER_W: f32 = 324.0;

/// 单个快捷键组合：一组按 `+` 组合的键帽（如 `["Ctrl", "Shift", "E"]`）。
pub(in crate::workspace) type KeyCombo = &'static [&'static str];

pub(in crate::workspace) struct ShortcutRow {
    pub(in crate::workspace) label: &'static str,
    /// 可选替代组合，每个组合画成一个键帽。
    pub(in crate::workspace) combos: &'static [KeyCombo],
    /// 额外检索词（中英文别名或符号，供过滤框模糊匹配）。
    pub(in crate::workspace) keywords: &'static str,
}

/// 清单的分组。侧边面板里每组可以单独展开，设置页按 [`ShortcutPage`] 归到几个标签下
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum ShortcutGroup {
    Workspace,
    View,
    Browse,
    Editing,
    Source,
    Format,
    Whiteboard,
    Present,
    Lightbox,
    Markdown,
}

/// 设置页「快捷键」顶部的标签
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) enum ShortcutPage {
    #[default]
    General,
    Editing,
    Format,
    Whiteboard,
    Present,
    Markdown,
}

impl ShortcutPage {
    pub(in crate::workspace) const ALL: [Self; 6] =
        [Self::General, Self::Editing, Self::Format, Self::Whiteboard, Self::Present, Self::Markdown];

    pub(in crate::workspace) fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::General => locale.text("sc_page_general"),
            Self::Editing => locale.text("sc_page_editing"),
            Self::Format => locale.text("sc_page_format"),
            Self::Whiteboard => locale.text("sc_group_whiteboard"),
            Self::Present => locale.text("sc_group_present"),
            Self::Markdown => locale.text("sc_group_markdown"),
        }
    }
}

impl ShortcutGroup {
    pub(in crate::workspace) fn page(self) -> ShortcutPage {
        match self {
            Self::Workspace | Self::View | Self::Browse => ShortcutPage::General,
            Self::Editing | Self::Source => ShortcutPage::Editing,
            Self::Format => ShortcutPage::Format,
            Self::Whiteboard => ShortcutPage::Whiteboard,
            Self::Present | Self::Lightbox => ShortcutPage::Present,
            Self::Markdown => ShortcutPage::Markdown,
        }
    }
}

pub(in crate::workspace) struct ShortcutSection {
    pub(in crate::workspace) group: ShortcutGroup,
    pub(in crate::workspace) title: &'static str,
    pub(in crate::workspace) rows: Vec<ShortcutRow>,
}

impl ShortcutSection {
    /// 搜索时留下匹配的行；搜到组名时整组都留下
    pub(in crate::workspace) fn filtered(mut self, query: &str) -> Self {
        if !self.title.to_lowercase().contains(query) {
            self.rows.retain(|row| row.matches(query));
        }
        self
    }
}

impl ShortcutRow {
    fn key(label: &'static str, combos: &'static [KeyCombo], keywords: &'static str) -> Self {
        Self {
            label,
            combos,
            keywords,
        }
    }

    pub(in crate::workspace) fn matches(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        if self.label.to_lowercase().contains(query) || self.keywords.contains(query) {
            return true;
        }
        self.combos.iter().any(|combo| {
            let spaced = combo.join(" ").to_lowercase();
            spaced.contains(query)
                || combo.join("+").to_lowercase().contains(query)
                || single_combos(combo).iter().any(|single| single.to_lowercase().contains(query))
        })
    }
}

/// 合在一起写的键（`Ctrl+Z/Y`、`Alt+1–9`、方向键）拆成一个个组合，写成 `Ctrl+Z` 的样子
fn single_combos(combo: &[&str]) -> Vec<String> {
    let Some((last, modifiers)) = combo.split_last() else {
        return Vec::new();
    };
    let keys: Vec<&str> = match *last {
        "0–6" => "0 1 2 3 4 5 6".split(' ').collect(),
        "1–9" => "1 2 3 4 5 6 7 8 9".split(' ').collect(),
        "方向键" | "Arrows" => "← → ↑ ↓".split(' ').collect(),
        pair if pair.chars().count() > 1 && pair.contains('/') => pair.split('/').collect(),
        key => vec![key],
    };
    keys.iter().map(|key| modifiers.iter().chain([key]).copied().collect::<Vec<_>>().join("+")).collect()
}

/// 组装与当前代码实际绑定完全一致的快捷键与 Markdown 语法清单。
pub(in crate::workspace) fn shortcut_sections(locale: Locale) -> Vec<ShortcutSection> {
    const MD_ZH: [&[KeyCombo]; 14] = [
        &[&["# 空格"]],
        &[&["- 空格"], &["* 空格"]],
        &[&["1. 空格"]],
        &[&["[]"], &["[ ] 空格"]],
        &[&["> 空格"]],
        &[&["> [!TIP] 空格"], &["/提示块"]],
        &[&["**文字**"], &["*文字*"]],
        &[&["~~文字~~"], &["==文字=="]],
        &[&["`代码`"], &["$公式$"]],
        &[&["[TOC] Enter"]],
        &[&[":名称:"], &["^上标^"]],
        &[&["[文字](网址)"], &["![描述](地址)"]],
        &[&["[[文件名]]"]],
        &[&["/脚注"], &["[^1]"]],
    ];
    const MD_EN: [&[KeyCombo]; 14] = [
        &[&["# Space"]],
        &[&["- Space"], &["* Space"]],
        &[&["1. Space"]],
        &[&["[]"], &["[ ] Space"]],
        &[&["> Space"]],
        &[&["> [!TIP] Space"], &["/callout"]],
        &[&["**text**"], &["*text*"]],
        &[&["~~text~~"], &["==text=="]],
        &[&["`code`"], &["$math$"]],
        &[&["[TOC] Enter"]],
        &[&[":name:"], &["^sup^"]],
        &[&["[text](url)"], &["![alt](url)"]],
        &[&["[[file]]"]],
        &[&["/footnote"], &["[^1]"]],
    ];
    let [
        md_heading,
        md_bullet,
        md_ordered,
        md_task,
        md_quote,
        md_alert,
        md_bold,
        md_strike,
        md_code,
        md_toc,
        md_emoji_sup,
        md_link_image,
        md_wikilink,
        md_footnote,
    ] = if locale == Locale::Chinese { MD_ZH } else { MD_EN };
    let tab_mouse: &'static [KeyCombo] = if locale == Locale::Chinese {
        &[&["中键"], &["双击"]]
    } else {
        &[&["Middle"], &["Dbl-Click"]]
    };
    let ctrl_click: &'static [KeyCombo] = if locale == Locale::Chinese {
        &[&["Ctrl", "点击"]]
    } else {
        &[&["Ctrl", "Click"]]
    };
    let zoom_combos: &'static [KeyCombo] = if locale == Locale::Chinese {
        &[&["Ctrl", "="], &["Ctrl", "-"], &["Ctrl", "滚轮"], &["双指捏合"]]
    } else {
        &[&["Ctrl", "="], &["Ctrl", "-"], &["Ctrl", "Scroll"], &["Pinch"]]
    };
    let wb_nudge_combos: &'static [KeyCombo] = if locale == Locale::Chinese {
        &[&["↑ ↓ ← →"], &["Shift", "方向键"]]
    } else {
        &[&["↑ ↓ ← →"], &["Shift", "Arrows"]]
    };
    let wb_align_combos: &'static [KeyCombo] =
        if locale == Locale::Chinese { &[&["Ctrl", "Shift", "方向键"]] } else { &[&["Ctrl", "Shift", "Arrows"]] };
    let wb_snap_combos: &'static [KeyCombo] =
        if locale == Locale::Chinese { &[&["Ctrl", "拖动"]] } else { &[&["Ctrl", "Drag"]] };
    let wb_constrain_combos: &'static [KeyCombo] =
        if locale == Locale::Chinese { &[&["Shift", "拖动"]] } else { &[&["Shift", "Drag"]] };
    let wb_wheel_combos: &'static [KeyCombo] =
        if locale == Locale::Chinese { &[&["滚轮"], &["Ctrl", "滚轮"]] } else { &[&["Scroll"], &["Ctrl", "Scroll"]] };
    let src_mouse_combos: &'static [KeyCombo] =
        if locale == Locale::Chinese { &[&["Alt", "点击"], &["Alt", "拖动"]] } else { &[&["Alt", "Click"], &["Alt", "Drag"]] };
    let extend_combos: &'static [KeyCombo] = if locale == Locale::Chinese {
        &[&["Shift", "方向键"], &["Shift", "点击"]]
    } else {
        &[&["Shift", "Arrows"], &["Shift", "Click"]]
    };

    vec![
        ShortcutSection {
            group: ShortcutGroup::Workspace,
            title: locale.text("sc_group_workspace"),
            rows: vec![
                ShortcutRow::key(locale.text("home_new_doc"), &[&["Ctrl", "N"]], "new document xinjian"),
                ShortcutRow::key(locale.text("ctx_open_file"), &[&["Ctrl", "O"]], "open file dakai"),
                ShortcutRow::key(locale.text("open_folder"), &[&["Ctrl", "Shift", "O"]], "open folder workspace mulu"),
                ShortcutRow::key(locale.text("btn_save"), &[&["Ctrl", "S"]], "save baocun"),
                ShortcutRow::key(locale.text("cmd_save_as"), &[&["Ctrl", "Shift", "S"]], "save as lingcunwei"),
                ShortcutRow::key(
                    locale.text("sc_toggle_home"),
                    &[&["Ctrl", "Shift", "H"]],
                    "home editor zhuye shouye fanhui",
                ),
                ShortcutRow::key(
                    locale.text("sc_scratch_board"),
                    &[&["Ctrl", "Shift", "B"]],
                    "whiteboard scratch draft excalidraw baiban caogao",
                ),
                ShortcutRow::key(locale.text("menu_command_palette"), &[&["Ctrl", "P"]], "command palette minglin"),
                ShortcutRow::key(locale.text("settings_title"), &[&["Ctrl", ","]], "settings preferences shezhi"),
                ShortcutRow::key(
                    locale.text("menu_shortcuts"),
                    &[&["Ctrl", "Shift", "/"]],
                    "shortcuts keymap help kuaijiejian ?",
                ),
                ShortcutRow::key(locale.text("sc_close_tab"), &[&["Ctrl", "W"]], "close tab guanbi"),
                ShortcutRow::key(
                    locale.text("tab_reopen_closed"),
                    &[&["Ctrl", "Shift", "T"]],
                    "reopen closed tab huifu",
                ),
                ShortcutRow::key(
                    locale.text("sc_cycle_tabs"),
                    &[&["Ctrl", "Tab"], &["Ctrl", "Shift", "Tab"], &["Ctrl", "PgUp/PgDn"]],
                    "next prev switch tab qiehuan pageup pagedown",
                ),
                ShortcutRow::key(
                    locale.text("sc_jump_tab"),
                    &[&["Alt", "1–9"]],
                    "jump tab 1 2 3 9",
                ),
                ShortcutRow::key(
                    locale.text("sc_tab_mouse"),
                    tab_mouse,
                    "middle click double click tab mouse",
                ),
                ShortcutRow::key(
                    locale.text("sc_context_menu"),
                    &[&["Menu"], &["Shift", "F10"]],
                    "context menu right click home editor whiteboard pin youjian caidan zhuye zhiding",
                ),
                ShortcutRow::key(
                    locale.text("sc_escape"),
                    &[&["Esc"]],
                    "escape close cancel overlay guanbi tuichu",
                ),
            ],
        },
        ShortcutSection {
            group: ShortcutGroup::View,
            title: locale.text("sc_group_view"),
            rows: vec![
                ShortcutRow::key(
                    locale.text("menu_find_replace"),
                    &[&["Ctrl", "F"], &["Ctrl", "H"]],
                    "find replace search chazhao tihuan",
                ),
                ShortcutRow::key(
                    locale.text("sc_find_step"),
                    &[&["Enter"], &["Shift", "Enter"]],
                    "find next previous match chazhao xiayichu shangyichu",
                ),
                ShortcutRow::key(
                    locale.text("sc_global_search"),
                    &[&["Ctrl", "Shift", "F"]],
                    "search workspace all files global replace quanju sousuo",
                ),
                ShortcutRow::key(
                    locale.text("sc_list_nav"),
                    &[&["↑ ↓"], &["Enter"], &["Tab"]],
                    "global search results version history slash menu emoji completion select open confirm quanju sousuo jieguo banben lishi xuanze queren buquan",
                ),
                ShortcutRow::key(locale.text("sc_toggle_sidebar"), &[&["Ctrl", "\\"]], "sidebar cebeilan"),
                ShortcutRow::key(
                    locale.text("sc_toggle_format_bar"),
                    &[&["Ctrl", "Shift", "\\"]],
                    "format bar toolbar geshi gongjulan",
                ),
                ShortcutRow::key(locale.text("sc_toggle_source"), &[&["Ctrl", "/"]], "source wysiwyg yuanma"),
                ShortcutRow::key(
                    locale.text("sc_cycle_page_width"),
                    &[&["Alt", "Shift", "W"]],
                    "page width standard wide full yekuan",
                ),
                ShortcutRow::key(locale.text("focus_mode"), &[&["F11"]], "focus mode zen distraction free zhuanzhu chenjin"),
                ShortcutRow::key(locale.text("sc_focus_mode"), &[&["F8"]], "focus paragraph duanluo jujiao"),
                ShortcutRow::key(locale.text("sc_typewriter_mode"), &[&["F9"]], "typewriter daziji"),
                ShortcutRow::key(
                    locale.text("sc_editor_zoom"),
                    zoom_combos,
                    "zoom scale font size wheel pinch suofang zihao gunlun + -",
                ),
                ShortcutRow::key(
                    locale.text("sc_editor_zoom_reset"),
                    &[&["Ctrl", "Shift", "0"]],
                    "zoom reset 100 chongzhi suofang",
                ),
            ],
        },
        ShortcutSection {
            group: ShortcutGroup::Browse,
            title: locale.text("sc_group_browse"),
            rows: vec![
                ShortcutRow::key(
                    locale.text("sc_focus_explorer"),
                    &[&["Ctrl", "Shift", "E"]],
                    "explorer file tree sidebar wenjianshu",
                ),
                ShortcutRow::key(
                    locale.text("sc_home_search"),
                    &[&["Ctrl", "F"]],
                    "home search documents zhuye sousuo wendang",
                ),
                ShortcutRow::key(
                    locale.text("sc_tree_nav"),
                    &[&["↑ ↓ ← →"]],
                    "home tree arrow select navigate expand collapse zhuye wenjianshu xuanze zhankai zhedie",
                ),
                ShortcutRow::key(
                    locale.text("sc_tree_enter"),
                    &[&["Enter"]],
                    "home tree open pin folder expand",
                ),
                ShortcutRow::key(
                    locale.text("sc_home_up"),
                    &[&["Backspace"]],
                    "home parent folder up zhuye shangji",
                ),
                ShortcutRow::key(locale.text("tree_rename"), &[&["F2"]], "rename chongmingming"),
                ShortcutRow::key(
                    locale.text("tree_delete_ok"),
                    &[&["Delete"]],
                    "delete trash recycle bin shanchu huishouzhan",
                ),
                ShortcutRow::key(locale.text("sc_tree_escape"), &[&["Esc"]], "escape return editor"),
            ],
        },
        ShortcutSection {
            group: ShortcutGroup::Editing,
            title: locale.text("sc_group_editing"),
            rows: vec![
                ShortcutRow::key(
                    locale.text("sc_undo_redo"),
                    &[&["Ctrl", "Z/Y"], &["Ctrl", "Shift", "Z"]],
                    "undo redo ctrl+shift+z chexiao chongzuo",
                ),
                ShortcutRow::key(
                    locale.text("sc_clipboard"),
                    &[&["Ctrl", "C/X/V"]],
                    "copy cut paste fuzhi jianqie zhantie",
                ),
                ShortcutRow::key(
                    locale.text("ctx_copy_md"),
                    &[&["Ctrl", "Shift", "C"]],
                    "copy markdown",
                ),
                ShortcutRow::key(
                    locale.text("ctx_paste_plain"),
                    &[&["Ctrl", "Shift", "V"]],
                    "paste plain text zhantie chun wenben",
                ),
                ShortcutRow::key(
                    locale.text("sc_voice_dictation"),
                    &[&["Alt", "Shift", "V"]],
                    "voice dictation speech mic asr yuyin tingxie",
                ),
                ShortcutRow::key(
                    locale.text("sc_meeting_mode"),
                    &[&["Alt", "Shift", "M"]],
                    "meeting mode conference transcript dual track huiyi moshi zhuzigao",
                ),
                ShortcutRow::key(locale.text("sc_select_all"), &[&["Ctrl", "A"]], "select all quanxuan"),
                ShortcutRow::key(
                    locale.text("sc_extend_selection"),
                    extend_combos,
                    "extend selection select text table cells xuanze wenzi biaoge quyu",
                ),
                ShortcutRow::key(
                    locale.text("sc_word_nav"),
                    &[&["Ctrl", "←/→"], &["Ctrl", "Backspace"]],
                    "word move delete",
                ),
                ShortcutRow::key(
                    locale.text("sc_line_edges"),
                    &[&["Home"], &["End"]],
                    "line start end hangshou hangwei",
                ),
                ShortcutRow::key(
                    locale.text("sc_page_scroll"),
                    &[&["PgUp"], &["PgDn"]],
                    "page up down scroll fanye",
                ),
                ShortcutRow::key(
                    locale.text("sc_doc_edges"),
                    &[&["Ctrl", "Home"], &["Ctrl", "End"]],
                    "document start end top bottom",
                ),
                ShortcutRow::key(
                    locale.text("sc_soft_break"),
                    &[&["Shift", "Enter"]],
                    "hard break newline huanhang",
                ),
                ShortcutRow::key(
                    locale.text("sc_ctrl_enter"),
                    &[&["Ctrl", "Enter"]],
                    "exit leave code block math callout tiaochu daimakuai gongshi tishikuai",
                ),
                ShortcutRow::key(
                    locale.text("sc_move_block"),
                    &[&["Alt", "↑/↓"]],
                    "move block up down shangyi xiayi",
                ),
                ShortcutRow::key(
                    locale.text("sc_table_cell"),
                    &[&["Tab"], &["Shift", "Tab"]],
                    "table next previous cell biaoge danyuange xiayige shangyige",
                ),
                ShortcutRow::key(
                    locale.text("sc_table_row"),
                    &[&["Enter"]],
                    "table next row add biaoge xiayihang xinzeng",
                ),
                ShortcutRow::key(
                    locale.text("sc_table_delete"),
                    &[&["Delete"]],
                    "table clear cells delete rows columns biaoge qingkong shanchu hang lie",
                ),
            ],
        },
        ShortcutSection {
            group: ShortcutGroup::Source,
            title: locale.text("sc_group_source"),
            rows: vec![
                ShortcutRow::key(
                    locale.text("sc_src_next"),
                    &[&["Ctrl", "D"]],
                    "source mode select next occurrence same text multi cursor yuanma xuanzhong xiayige xiangtong duoguangbiao",
                ),
                ShortcutRow::key(
                    locale.text("sc_src_all"),
                    &[&["Ctrl", "Shift", "L"]],
                    "source mode select all occurrences same text multi cursor yuanma xuanzhong quanbu xiangtong duoguangbiao",
                ),
                ShortcutRow::key(
                    locale.text("sc_source_cursors"),
                    &[&["Ctrl", "Alt", "↑/↓"]],
                    "source mode multiple cursors multi caret yuanma duoguangbiao",
                ),
                ShortcutRow::key(
                    locale.text("sc_src_mouse"),
                    src_mouse_combos,
                    "source mode alt click cursor column block selection yuanma duoguangbiao liexuanze",
                ),
                ShortcutRow::key(
                    locale.text("sc_src_move_line"),
                    &[&["Alt", "↑/↓"]],
                    "source mode move line up down yuanma zhenghang shangyi xiayi",
                ),
                ShortcutRow::key(
                    locale.text("sc_src_copy_line"),
                    &[&["Alt", "Shift", "↑/↓"]],
                    "source mode copy duplicate line up down yuanma zhenghang fuzhi",
                ),
                ShortcutRow::key(
                    locale.text("sc_src_delete_line"),
                    &[&["Ctrl", "Shift", "Backspace"]],
                    "source mode delete line yuanma zhenghang shanchu",
                ),
                ShortcutRow::key(
                    locale.text("sc_src_comment"),
                    &[&["Alt", "Shift", "A"]],
                    "source mode toggle comment html yuanma zhushi yincang",
                ),
            ],
        },
        ShortcutSection {
            group: ShortcutGroup::Format,
            title: locale.text("sc_group_format"),
            rows: vec![
                ShortcutRow::key(locale.text("sc_bold"), &[&["Ctrl", "B"]], "bold jiacu cuti"),
                ShortcutRow::key(locale.text("sc_italic"), &[&["Ctrl", "I"]], "italic xieti"),
                ShortcutRow::key(
                    locale.text("sc_strike"),
                    &[&["Alt", "Shift", "5"]],
                    "strikethrough shanchuxian",
                ),
                ShortcutRow::key(locale.text("sc_inline_code"), &[&["Ctrl", "`"]], "inline code daima"),
                ShortcutRow::key(locale.text("sc_link"), &[&["Ctrl", "K"]], "link url lianjie"),
                ShortcutRow::key(
                    locale.text("sc_ctrl_click_link"),
                    ctrl_click,
                    "open link browser document wikilink footnote lianjie wendang jiaozhu",
                ),
                ShortcutRow::key(locale.text("fmt_table"), &[&["Ctrl", "T"]], "table biaoge"),
                ShortcutRow::key(
                    locale.text("sc_headings"),
                    &[&["Ctrl", "0–6"]],
                    "heading paragraph h1 h2 h3 biaoti zhengwen",
                ),
                ShortcutRow::key(
                    locale.text("sc_toggle_quote"),
                    &[&["Ctrl", "Shift", "Q"]],
                    "blockquote quote yinyong",
                ),
                ShortcutRow::key(
                    locale.text("blk_ordered"),
                    &[&["Ctrl", "Shift", "7"]],
                    "ordered numbered list youxuliebiao",
                ),
                ShortcutRow::key(
                    locale.text("blk_bullet"),
                    &[&["Ctrl", "Shift", "8"]],
                    "bullet unordered list wuxuliebiao",
                ),
                ShortcutRow::key(
                    locale.text("blk_task"),
                    &[&["Ctrl", "Shift", "9"]],
                    "task todo checklist checkbox renwu daiban",
                ),
                ShortcutRow::key(
                    locale.text("sc_indent"),
                    &[&["Tab"], &["Shift", "Tab"], &["Ctrl", "]"], &["Ctrl", "["]],
                    "indent outdent list suojin liebiao",
                ),
                ShortcutRow::key(
                    locale.text("sc_insert_code_block"),
                    &[&["Ctrl", "Shift", "K"]],
                    "code block fence daimakuai",
                ),
                ShortcutRow::key(
                    locale.text("sc_code_find"),
                    &[&["Alt", "F"]],
                    "code block find replace chazhao tihuan daimakuai",
                ),
                ShortcutRow::key(
                    locale.text("sc_format_code"),
                    &[&["Alt", "Shift", "F"]],
                    "format code spl splunk logease geshihua paiban daimakuai",
                ),
                ShortcutRow::key(
                    locale.text("sc_insert_math_block"),
                    &[&["Ctrl", "Shift", "M"]],
                    "math latex formula gongshi",
                ),
                ShortcutRow::key(
                    locale.text("sc_insert_image"),
                    &[&["Ctrl", "Shift", "I"]],
                    "image photo picture tupian charu",
                ),
                ShortcutRow::key(
                    locale.text("sc_insert_mermaid"),
                    &[&["Ctrl", "Shift", "G"]],
                    "mermaid diagram flowchart graph tubiao liuchengtu",
                ),
                ShortcutRow::key(
                    locale.text("sc_insert_whiteboard"),
                    &[&["Ctrl", "Shift", "D"]],
                    "whiteboard draw excalidraw baiban huatu",
                ),
            ],
        },
        ShortcutSection {
            group: ShortcutGroup::Whiteboard,
            title: locale.text("sc_group_whiteboard"),
            rows: vec![
                ShortcutRow::key(
                    locale.text("sc_wb_select_hand"),
                    &[&["V"], &["H"], &["Space"]],
                    "whiteboard select hand pan 1 baiban xuanze pingyi",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_shapes"),
                    &[&["R"], &["D"], &["O"]],
                    "whiteboard rectangle diamond ellipse 2 3 4 juxing lingxing tuoyuan",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_lines"),
                    &[&["A"], &["L"], &["P"]],
                    "whiteboard arrow line draw pen 5 6 7 jiantou zhixian huabi",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_text_sticky"),
                    &[&["T"], &["N"], &["F"]],
                    "whiteboard text sticky note frame 8 9 wenzi bianqian huakuang",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_extra_tools"),
                    &[&["S"], &["B"], &["K"], &["C"], &["E"]],
                    "whiteboard lasso bucket laser comment eraser 0 taosuo youqitong jiguangbi pinglun xiangpi",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_numbers"),
                    &[&["1–9"], &["0"]],
                    "whiteboard number keys select tool baiban shuzi gongju",
                ),
                ShortcutRow::key(
                    locale.text("wb_keep_tool"),
                    &[&["Q"]],
                    "whiteboard keep tool pin lianxu shiyong gongju",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_constrain"),
                    wb_constrain_combos,
                    "whiteboard square circle angle shift zhengfangxing zhengyuan jiaodu",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_finish_line"),
                    &[&["Enter"]],
                    "whiteboard finish polyline line arrow duoduanxian zhexian jiantou",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_commit"),
                    &[&["Ctrl", "Enter"]],
                    "whiteboard finish text insert mermaid confirm baiban wenzi wancheng daoru",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_hide_comments"),
                    &[&["Shift", "C"]],
                    "whiteboard comment pin hide show pinglun yincang xianshi",
                ),
                ShortcutRow::key(
                    locale.text("wb_image"),
                    &[&["I"]],
                    "whiteboard insert image tupian",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_edit"),
                    &[&["Ctrl", "Z"], &["Ctrl", "Y"], &["Ctrl", "D"], &["Delete"]],
                    "whiteboard undo redo duplicate delete chexiao chongzuo fuzhi shanchu",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_clipboard"),
                    &[&["Ctrl", "A/C/X/V"]],
                    "whiteboard select all copy cut paste quanxuan fuzhi jianqie zhantie",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_group"),
                    &[&["Ctrl", "G"], &["Ctrl", "Shift", "G"]],
                    "whiteboard group ungroup bianzu quxiaobianzu",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_align"),
                    wb_align_combos,
                    "whiteboard align left right top bottom duiqi",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_snap"),
                    wb_snap_combos,
                    "whiteboard snap align guides duiqi xifu cankaoxian",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_style"),
                    &[&["Ctrl", "Shift", "C"], &["Ctrl", "Shift", "V"]],
                    "whiteboard copy paste style format fuzhi zhantie yangshi",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_lock"),
                    &[&["Ctrl", "Shift", "L"]],
                    "whiteboard lock unlock suoding jiesuo",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_layers"),
                    &[&["Ctrl", "]"], &["Ctrl", "["]],
                    "whiteboard layer order forward backward tuceng shangyi xiayi",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_layers_edge"),
                    &[&["Ctrl", "Shift", "]"], &["Ctrl", "Shift", "["]],
                    "whiteboard layer bring to front send to back tuceng zhiding zhidi",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_nudge"),
                    wb_nudge_combos,
                    "whiteboard nudge move arrow weitiao yidong",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_zoom"),
                    &[&["Ctrl", "="], &["Ctrl", "-"], &["Ctrl", "0"], &["Shift", "1"]],
                    "whiteboard zoom fit reset 100 suofang shiying",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_wheel"),
                    wb_wheel_combos,
                    "whiteboard pan zoom wheel scroll pingyi suofang gunlun",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_io"),
                    &[&["Ctrl", "F"], &["Ctrl", "O"], &["Ctrl", "Shift", "E"]],
                    "whiteboard find import export excalidraw chazhao daoru daochu",
                ),
                ShortcutRow::key(
                    locale.text("wb_mermaid"),
                    &[&["Ctrl", "M"]],
                    "whiteboard import mermaid diagram flowchart daoru liuchengtu",
                ),
                ShortcutRow::key(
                    locale.text("wb_voice"),
                    &[&["Alt", "Shift", "V"]],
                    "whiteboard voice typing dictation speech yuyin shuru tingxie",
                ),
                ShortcutRow::key(
                    locale.text("sc_wb_save_exit"),
                    &[&["Ctrl", "S"], &["Esc"]],
                    "whiteboard save exit close baocun tuichu",
                ),
            ],
        },
        ShortcutSection {
            group: ShortcutGroup::Present,
            title: locale.text("sc_group_present"),
            rows: vec![
                ShortcutRow::key(
                    locale.text("cmd_present_from_start"),
                    &[&["F5"]],
                    "present slides slideshow ppt start yanshi fangying huandengpian",
                ),
                ShortcutRow::key(
                    locale.text("cmd_present_from_current"),
                    &[&["Shift", "F5"]],
                    "present slides slideshow ppt current yanshi fangying dangqianye",
                ),
                ShortcutRow::key(
                    locale.text("sc_present_next"),
                    &[&["→ ↓"], &["Space"], &["Enter"], &["PgDn"], &["N"]],
                    "present ppt next slide xiayiye fanye",
                ),
                ShortcutRow::key(
                    locale.text("sc_present_prev"),
                    &[&["← ↑"], &["Shift", "Space"], &["Backspace"], &["PgUp"]],
                    "present ppt prev previous slide shangyiye fanye",
                ),
                ShortcutRow::key(
                    locale.text("sc_present_edges"),
                    &[&["Home"], &["End"]],
                    "present ppt first last slide shouye moye",
                ),
                ShortcutRow::key(
                    locale.text("sc_present_tools"),
                    &[&["V"], &["P"], &["K"], &["E"]],
                    "present ppt pointer pen laser eraser zhizhen huabi jiguangbi xiangpica",
                ),
                ShortcutRow::key(
                    locale.text("sc_present_clear_ink"),
                    &[&["Delete"]],
                    "present ppt clear ink qingchu biji",
                ),
                ShortcutRow::key(
                    locale.text("sc_present_captions"),
                    &[&["C"]],
                    "present ppt live captions subtitles speech voice shishi zimu yuyin",
                ),
                ShortcutRow::key(
                    locale.text("sc_present_playback"),
                    &[&["R"]],
                    "present ppt sequence diagram play step autoplay shixutu zhubu bofang",
                ),
                ShortcutRow::key(
                    locale.text("sc_present_cases"),
                    &[&["1"], &["…"], &["9"]],
                    "present ppt sequence diagram case branch qingkuang fenzhi",
                ),
                ShortcutRow::key(
                    locale.text("sc_present_exit"),
                    &[&["Esc"]],
                    "present ppt exit stop tuichu yanshi",
                ),
            ],
        },
        ShortcutSection {
            group: ShortcutGroup::Lightbox,
            title: locale.text("sc_group_lightbox"),
            rows: vec![
                ShortcutRow::key(
                    locale.text("sc_lightbox_zoom"),
                    &[&["+"], &["-"]],
                    "image lightbox mermaid zoom in out tupian fangda suoxiao",
                ),
                ShortcutRow::key(
                    locale.text("sc_lightbox_fit_actual"),
                    &[&["0"], &["1"]],
                    "image lightbox fit window actual size 100 shiying yuanshi",
                ),
                ShortcutRow::key(
                    locale.text("sc_lightbox_fullscreen"),
                    &[&["F"], &["F11"]],
                    "image lightbox fullscreen quanping",
                ),
                ShortcutRow::key(
                    locale.text("sc_lightbox_play"),
                    &[&["Space"]],
                    "image lightbox gif apng webp animation sequence diagram play pause donghua dongtu shixutu bofang zanting",
                ),
                ShortcutRow::key(
                    locale.text("sc_lightbox_steps"),
                    &[&["←"], &["→"]],
                    "sequence diagram play step next previous shixutu zhubu bofang shangyibu xiayibu",
                ),
                ShortcutRow::key(
                    locale.text("copy_image"),
                    &[&["Ctrl", "C"]],
                    "image lightbox copy fuzhi tupian",
                ),
                ShortcutRow::key(
                    locale.text("sc_lightbox_exit"),
                    &[&["Esc"]],
                    "image lightbox exit close tuichu guanbi",
                ),
            ],
        },
        ShortcutSection {
            group: ShortcutGroup::Markdown,
            title: locale.text("sc_group_markdown"),
            rows: vec![
                ShortcutRow::key(
                    locale.text("sc_md_slash"),
                    &[&["/"]],
                    "slash command insert xiegang",
                ),
                ShortcutRow::key(
                    locale.text("sc_md_fence"),
                    &[&["```"]],
                    "code block language daimakuai",
                ),
                ShortcutRow::key(
                    locale.text("sc_md_heading"),
                    md_heading,
                    "heading h1 h2 h3 # biaoti",
                ),
                ShortcutRow::key(
                    locale.text("blk_bullet"),
                    md_bullet,
                    "bullet list - * wuxuliebiao",
                ),
                ShortcutRow::key(
                    locale.text("blk_ordered"),
                    md_ordered,
                    "ordered list 1. youxuliebiao",
                ),
                ShortcutRow::key(
                    locale.text("blk_task"),
                    md_task,
                    "task todo checkbox [] [x] renwu daiban",
                ),
                ShortcutRow::key(
                    locale.text("blk_quote"),
                    md_quote,
                    "blockquote > yinyong",
                ),
                ShortcutRow::key(
                    locale.text("fmt_alert"),
                    md_alert,
                    "callout alert note tip warning [!tip] slash tishikuai gaoliangkuai 提示块 高亮块",
                ),
                ShortcutRow::key(
                    locale.text("fmt_divider"),
                    &[&["--- Enter"]],
                    "divider hr rule fengexian",
                ),
                ShortcutRow::key(
                    locale.text("slash_toc"),
                    md_toc,
                    "toc table of contents mulu",
                ),
                ShortcutRow::key(
                    locale.text("sc_md_bold_italic"),
                    md_bold,
                    "bold italic ** * jiacu xieti",
                ),
                ShortcutRow::key(
                    locale.text("sc_md_strike_mark"),
                    md_strike,
                    "strikethrough highlight mark ~~ == gaoliang shanchuxian",
                ),
                ShortcutRow::key(
                    locale.text("sc_md_code_math"),
                    md_code,
                    "inline code math latex ` $ $$ gongshi",
                ),
                ShortcutRow::key(
                    locale.text("sc_md_link_image"),
                    md_link_image,
                    "link url image picture lianjie tupian",
                ),
                ShortcutRow::key(
                    locale.text("sc_md_wikilink"),
                    md_wikilink,
                    "wikilink wiki link backlink [[ ]] shuangxiang lianjie shuanglian",
                ),
                ShortcutRow::key(
                    locale.text("slash_footnote"),
                    md_footnote,
                    "footnote reference jiaozhu",
                ),
                ShortcutRow::key(
                    locale.text("sc_md_emoji_sup"),
                    md_emoji_sup,
                    "emoji shortcode superscript biaoqing shangbiao",
                ),
            ],
        },
    ]
}

/// 一个组合画成一个键帽，`+` 用浅色
fn render_combo(combo: KeyCombo, pal: Palette) -> impl IntoElement {
    let mut cap = h_flex()
        .flex_none()
        .h(px(22.))
        .min_w(px(22.))
        .px(px(7.))
        .gap(px(3.))
        .justify_center()
        .rounded(px(6.))
        .bg(pal.card_surface)
        .border_1()
        .border_color(pal.border)
        .text_size(px(11.5))
        .text_color(pal.text);
    for (ix, key) in combo.iter().enumerate() {
        if ix > 0 {
            cap = cap.child(div().text_color(pal.text_dimmed).child("+"));
        }
        cap = cap.child(*key);
    }
    cap
}

/// 一行右侧的全部组合，靠右排，放不下时在组合之间换行
pub(in crate::workspace) fn render_key_combos(combos: &'static [KeyCombo], max_w: f32, pal: Palette) -> impl IntoElement {
    h_flex()
        .flex_none()
        .max_w(px(max_w))
        .flex_wrap()
        .justify_end()
        .gap(px(5.))
        .children(combos.iter().map(|combo| render_combo(combo, pal)))
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn set_shortcuts_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.shortcuts_open == open {
            return;
        }
        self.shortcuts_open = open;
        if open {
            self.shortcuts_group = Some(self.shortcut_group_in_use());
            self.shortcuts_scroll.set_offset(Default::default());
        }
        if open && self.prefs.agent_panel_open {
            // 右侧只放一个面板
            self.prefs.agent_panel_open = false;
            self.agent_panel_tween.animate_to(0.0);
            crate::storage::save_prefs(&self.prefs);
        }
        self.shortcuts_tween
            .animate_to(if open { SHORTCUTS_DRAWER_W + theme::GAP } else { 0.0 });
        if !open {
            if !self.shortcuts_filter_input.read(cx).value().is_empty() {
                self.shortcuts_filter_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
            }
            if !self.show_home && !window.has_active_dialog(cx) {
                self.focus_active_editor(window, cx);
            }
        }
        cx.notify();
    }

    /// 眼下用得上的那组快捷键
    fn shortcut_group_in_use(&self) -> ShortcutGroup {
        if self.show_home {
            ShortcutGroup::Browse
        } else if self.mode == EditorViewMode::SourceCode {
            ShortcutGroup::Source
        } else {
            ShortcutGroup::Editing
        }
    }

    fn render_shortcut_group(&self, section: ShortcutSection, searching: bool, pal: Palette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let group = section.group;
        let open = searching || self.shortcuts_group == Some(group);
        let rows = |section: ShortcutSection| {
            v_flex().w_full().pb(px(8.)).children(section.rows.into_iter().map(|row| {
                h_flex()
                    .w_full()
                    .min_h(px(32.))
                    .py(px(4.))
                    .px(px(8.))
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .text_color(pal.text_muted)
                            .child(row.label),
                    )
                    .child(render_key_combos(row.combos, 184.0, pal))
            }))
        };
        let header = h_flex()
            .id(("shortcut-group", group as usize))
            .w_full()
            .h(px(34.))
            .px(px(8.))
            .justify_between()
            .rounded(px(8.))
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(if open { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                    .text_color(pal.text)
                    .child(section.title),
            );
        // 搜索时列出的都是结果，分组不能折叠
        if searching {
            return v_flex().w_full().child(header).child(rows(section)).into_any_element();
        }
        let progress = motion::reveal_progress(("shortcut-rows", group as usize), open, window, cx);
        v_flex()
            .w_full()
            .child(
                header
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.shortcuts_group = (this.shortcuts_group != Some(group)).then_some(group);
                        cx.notify();
                    }))
                    .child(
                        Icon::default()
                            .path(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" })
                            .size(px(13.))
                            .flex_shrink_0()
                            .text_color(pal.text_dimmed),
                    ),
            )
            .when_some(progress, |d, progress| {
                d.child(motion::reveal_at(("shortcut-rows", group as usize), progress, rows(section)))
            })
            .into_any_element()
    }

    pub(in crate::workspace) fn render_shortcuts_drawer(
        &self,
        pal: Palette,
        anim_outer_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if anim_outer_w <= 0.5
            || (self.show_home
                && self.home.settings_open
                && self.home.settings_page == SettingsPage::Shortcuts)
        {
            return None;
        }
        let locale = Self::locale(cx);
        let full_outer_w = SHORTCUTS_DRAWER_W + theme::GAP;
        let opacity = (anim_outer_w / full_outer_w).clamp(0.0, 1.0);
        let query = self
            .shortcuts_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();

        let searching = !query.is_empty();
        let groups: Vec<AnyElement> = shortcut_sections(locale)
            .into_iter()
            .map(|section| section.filtered(&query))
            .filter(|section| !section.rows.is_empty())
            .map(|section| self.render_shortcut_group(section, searching, pal, window, cx))
            .collect();
        let mut content = v_flex().w_full().gap(px(2.));
        if groups.is_empty() {
            content = content.child(
                div()
                    .w_full()
                    .py(px(28.))
                    .text_xs()
                    .text_center()
                    .text_color(pal.text_dimmed)
                    .child(locale.text("shortcuts_no_match")),
            );
        }
        content = content.children(groups);

        let card = v_flex()
            .flex_none()
            .w(px(SHORTCUTS_DRAWER_W.max(anim_outer_w - theme::GAP)))
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .rounded(px(theme::PANEL_RADIUS))
            .bg(pal.sidebar_bg)
            .border_1()
            .border_color(pal.panel_border)
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .h(px(PANEL_HEADER_HEIGHT))
                    .items_center()
                    .justify_between()
                    .pl(px(12.))
                    .pr(px(8.))
                    .border_b_1()
                    .border_color(pal.subtle_border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(7.))
                            .min_w_0()
                            .child(
                                Icon::default()
                                    .path("icons/keyboard.svg")
                                    .size(px(15.))
                                    .flex_shrink_0()
                                    .text_color(pal.text_muted),
                            )
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .truncate()
                                    .child(locale.text("menu_shortcuts")),
                            ),
                    )
                    .child(
                        Button::new("btn-shortcuts-close")
                            .ghost()
                            .w(px(PANEL_HEADER_BTN_SIZE))
                            .h(px(PANEL_HEADER_BTN_SIZE))
                            .rounded(px(6.))
                            .p_0()
                            .child(
                                Icon::default()
                                    .path("icons/x.svg")
                                    .size(px(15.))
                                    .text_color(pal.text_muted),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_shortcuts_open(false, window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .px(px(12.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(pal.subtle_border)
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                        if ev.keystroke.key.as_str() == "escape" {
                            if !this.shortcuts_filter_input.read(cx).value().is_empty() {
                                this.shortcuts_filter_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                            } else {
                                this.set_shortcuts_open(false, window, cx);
                            }
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(34.))
                            .items_center()
                            .gap(px(6.))
                            .rounded(px(8.))
                            .bg(pal.card_surface)
                            .border_1()
                            .border_color(pal.border)
                            .px(px(10.))
                            .child(
                                Icon::default()
                                    .path("icons/search.svg")
                                    .size(px(14.))
                                    .flex_shrink_0()
                                    .text_color(pal.text_dimmed),
                            )
                            .child(
                                div().flex_1().min_w_0().child(
                                    text_field::input(&self.shortcuts_filter_input)
                                        .small()
                                        .appearance(false)
                                        .bordered(false)
                                        .cleanable(true),
                                ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("shortcuts-drawer-body")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.shortcuts_scroll)
                            .px(px(8.))
                            .pt(px(8.))
                            .pb(px(20.))
                            .child(content),
                    )
                    .vertical_scrollbar(&self.shortcuts_scroll),
            );

        Some(
            h_flex()
                .flex_none()
                .w(px(anim_outer_w))
                .h_full()
                .overflow_hidden()
                .opacity(opacity)
                .child(div().flex_none().w(px(theme::GAP)).h_full())
                .child(card)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    /// 清单里的全部组合，合在一起写的键拆成单个按键
    fn listed_combos() -> BTreeSet<String> {
        shortcut_sections(Locale::Chinese)
            .iter()
            .flat_map(|section| &section.rows)
            .flat_map(|row| row.combos)
            .flat_map(|combo| single_combos(combo))
            .collect()
    }

    /// 界面上写着的快捷键：菜单里的 `"ctrl-shift-v"`，按钮提示里的 `(Ctrl+S)` 和 `"Ctrl+D"`
    fn hints_in(source: &str) -> Vec<String> {
        let source = source.replace("\\\\", "\\");
        let is_combo = |text: &str| {
            text.len() <= 24 && !text.contains(char::is_whitespace) && ["Ctrl+", "Shift+", "Alt+"].iter().any(|m| text.starts_with(m))
        };
        let is_function_key =
            |text: &str| text.strip_prefix('F').is_some_and(|n| (1..=2).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()));
        let mut out = Vec::new();
        for (open, close) in [("(", ")"), ("\"", "\"")] {
            for (at, _) in source.match_indices(open) {
                let Some(text) = source[at + 1..].split(close).next() else { continue };
                if is_combo(text) || (open == "(" && is_function_key(text)) {
                    out.push(text.to_string());
                }
                let spec: Vec<&str> = text.split('-').collect();
                if open == "\"" && spec.len() >= 2 && spec[..spec.len() - 1].iter().all(|m| matches!(*m, "ctrl" | "shift" | "alt")) {
                    let named = spec.iter().map(|part| {
                        let mut chars = part.chars();
                        chars.next().map_or(String::new(), |c| c.to_uppercase().chain(chars).collect())
                    });
                    out.push(named.collect::<Vec<_>>().join("+"));
                }
            }
        }
        out
    }

    fn visit(directory: &Path, hints: &mut BTreeSet<String>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, hints);
            } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("shortcuts_drawer.rs") {
                hints.extend(hints_in(&std::fs::read_to_string(&path).unwrap()));
            }
        }
    }

    #[test]
    fn every_shortcut_shown_in_menus_and_tooltips_is_listed() {
        let mut hints = BTreeSet::new();
        visit(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut hints);
        for locale in [include_str!("../../../locales/zh_CN.json"), include_str!("../../../locales/en_US.json")] {
            hints.extend(hints_in(locale));
        }
        for shown in ["Ctrl+Shift+V", "Ctrl+Shift+L", "Ctrl+S", "Ctrl+\\", "F8"] {
            assert!(hints.contains(shown), "the scan no longer finds {shown}");
        }
        let listed = listed_combos();
        let missing: Vec<_> = hints
            .iter()
            // 放大按钮上写的是 Ctrl++，和 Ctrl+= 是同一个键；清单取的是中文，方向键写成箭头
            .filter(|hint| !listed.contains(&hint.replace("Ctrl++", "Ctrl+=").replace("Click", "点击").replace("+Up", "+↑").replace("+Down", "+↓")))
            .collect();
        assert!(missing.is_empty(), "not in the shortcuts panel: {missing:?}");
    }

    #[test]
    fn shortcut_sections_cover_all_feature_groups_in_both_locales() {
        for locale in [Locale::Chinese, Locale::English] {
            let sections = shortcut_sections(locale);
            for page in ShortcutPage::ALL {
                assert!(sections.iter().any(|s| s.group.page() == page), "{page:?} is empty");
            }
            for section in &sections {
                assert!(!section.title.is_empty());
                assert!(!section.rows.is_empty());
                for row in &section.rows {
                    assert!(!row.label.is_empty());
                    assert!(!row.combos.is_empty());
                    // 搜索时只把输入转成小写，这里有大写就搜不到
                    assert_eq!(row.keywords, row.keywords.to_lowercase(), "{}", row.label);
                    for combo in row.combos {
                        assert!(!combo.is_empty());
                    }
                }
            }
            // 演示模式与白板快捷方式均可通过搜索检索到
            assert!(sections.iter().any(|s| s.rows.iter().any(|r| r.matches("f5"))));
            assert!(sections.iter().any(|s| s.rows.iter().any(|r| r.matches("whiteboard"))));
            assert!(sections.iter().any(|s| s.rows.iter().any(|r| r.matches("alt+shift+w"))));
            assert!(sections.iter().any(|s| s.rows.iter().any(|r| r.matches("ctrl+shift+b"))));
            // 合在一起写的键，按单个组合也搜得到
            for query in ["ctrl+y", "ctrl+x", "alt+shift+↓", "alt+3"] {
                assert!(sections.iter().any(|s| s.rows.iter().any(|r| r.matches(query))), "{query}");
            }
        }
    }
}
