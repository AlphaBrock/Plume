//! 编辑区里锚定在块或光标处的瞬态浮层（斜杠菜单、围栏语言补全、块菜单、Emoji 选择器与
//! 行内补全）和居中命令面板的状态，以及它们的入场动画版本号。
//!
//! Emoji 搜索框、命令面板的 `CommandState` 与焦点陷阱句柄是 GPUI 实体，留在工作区上。

use gpui_kit::ScrollHandle;

use crate::workspace::types::{
    BlockMenuState, CommandPaletteOverlay, EmojiAutocompleteState, EmojiPickerState,
    FenceMenuState, SlashMenuState,
};

pub(in crate::workspace) struct OverlayState {
    /// `/` 斜杠命令面板。
    pub(in crate::workspace) slash_menu: Option<SlashMenuState>,
    pub(in crate::workspace) slash_anim_epoch: u64,
    /// ```` ``` ```` 围栏代码块语言下拉自动补全与滚动句柄。
    pub(in crate::workspace) fence_menu: Option<FenceMenuState>,
    pub(in crate::workspace) fence_scroll: ScrollHandle,
    /// 左侧块级操作菜单（2×6 转换网格 + 动作 + 在下方添加子菜单）。
    pub(in crate::workspace) block_menu: Option<BlockMenuState>,
    pub(in crate::workspace) block_menu_anim_epoch: u64,
    /// 表情符号选择器（用于 `/` 插入表情或点击高亮块图标更换表情）。
    pub(in crate::workspace) emoji_picker: Option<EmojiPickerState>,
    pub(in crate::workspace) emoji_anim_epoch: u64,
    /// 随机 Emoji 的种子（「随机」按钮和新建高亮块图标用）
    pub(in crate::workspace) emoji_seed: u64,
    /// 输入 `:keyword` 触发的行内 Emoji 自动补全浮层
    pub(in crate::workspace) emoji_autocomplete: Option<EmojiAutocompleteState>,
    pub(in crate::workspace) emoji_ac_anim_epoch: u64,
    /// `Ctrl+P` 命令面板的编辑器居中浮层快照。
    pub(in crate::workspace) command_palette: Option<CommandPaletteOverlay>,
    /// 命令面板退场淡出期间保留的最后快照（不拦截鼠标/键盘事件）。
    pub(in crate::workspace) exiting_command_palette: Option<CommandPaletteOverlay>,
    pub(in crate::workspace) command_palette_epoch: u64,
}

impl Default for OverlayState {
    fn default() -> Self {
        Self {
            slash_menu: None,
            slash_anim_epoch: 1,
            fence_menu: None,
            fence_scroll: ScrollHandle::new(),
            block_menu: None,
            block_menu_anim_epoch: 1,
            emoji_picker: None,
            emoji_anim_epoch: 1,
            emoji_seed: 1,
            emoji_autocomplete: None,
            emoji_ac_anim_epoch: 1,
            command_palette: None,
            exiting_command_palette: None,
            command_palette_epoch: 1,
        }
    }
}

impl OverlayState {
    /// 收起斜杠菜单、围栏语言补全、块菜单、Emoji 选择器与行内补全，返回之前是否开着其中任何一个
    pub(in crate::workspace) fn close_menus(&mut self) -> bool {
        let had = self.slash_menu.is_some()
            || self.fence_menu.is_some()
            || self.block_menu.is_some()
            || self.emoji_picker.is_some()
            || self.emoji_autocomplete.is_some();
        self.slash_menu = None;
        self.fence_menu = None;
        self.block_menu = None;
        self.emoji_picker = None;
        self.emoji_autocomplete = None;
        had
    }

    pub(in crate::workspace) fn bump_slash_anim(&mut self) {
        self.slash_anim_epoch = self.slash_anim_epoch.wrapping_add(1);
    }

    pub(in crate::workspace) fn bump_block_menu_anim(&mut self) {
        self.block_menu_anim_epoch = self.block_menu_anim_epoch.wrapping_add(1);
    }

    pub(in crate::workspace) fn bump_emoji_anim(&mut self) {
        self.emoji_anim_epoch = self.emoji_anim_epoch.wrapping_add(1);
    }

    pub(in crate::workspace) fn bump_emoji_ac_anim(&mut self) {
        self.emoji_ac_anim_epoch = self.emoji_ac_anim_epoch.wrapping_add(1);
    }

    /// 子菜单（插入表格 / 提示块类型）的动画键：斜杠菜单或块菜单任一重新打开都换键
    pub(in crate::workspace) fn submenu_anim_key(&self) -> u64 {
        self.slash_anim_epoch ^ self.block_menu_anim_epoch
    }

    /// 推进随机 Emoji 种子并返回新值
    pub(in crate::workspace) fn next_emoji_seed(&mut self, step: u64) -> u64 {
        self.emoji_seed = self.emoji_seed.wrapping_add(step);
        self.emoji_seed
    }

    /// 命令面板每次打开换一个动画版本号并返回它
    pub(in crate::workspace) fn next_command_palette_epoch(&mut self) -> u64 {
        self.command_palette_epoch = self.command_palette_epoch.wrapping_add(1);
        self.command_palette_epoch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::richtext::LeafAddr;

    #[test]
    fn close_menus_reports_and_clears() {
        let mut o = OverlayState::default();
        assert!(!o.close_menus());
        o.fence_menu = Some(FenceMenuState {
            addr: LeafAddr::Block(0),
            query: String::new(),
            selected: 0,
        });
        o.emoji_autocomplete = Some(EmojiAutocompleteState {
            addr: LeafAddr::Block(0),
            trigger_offset: 0,
            query: "sm".into(),
            selected: 0,
        });
        assert!(o.close_menus());
        assert!(o.fence_menu.is_none() && o.emoji_autocomplete.is_none());
        assert!(!o.close_menus());
    }

    #[test]
    fn epochs_and_seed_advance() {
        let mut o = OverlayState::default();
        let key = o.submenu_anim_key();
        o.bump_slash_anim();
        assert_ne!(o.submenu_anim_key(), key);
        o.bump_block_menu_anim();
        o.bump_emoji_anim();
        o.bump_emoji_ac_anim();
        assert_eq!(
            (o.slash_anim_epoch, o.block_menu_anim_epoch, o.emoji_anim_epoch, o.emoji_ac_anim_epoch),
            (2, 2, 2, 2)
        );
        assert_eq!(o.next_emoji_seed(1), 2);
        assert_eq!(o.next_emoji_seed(7), 9);
        assert_eq!(o.next_command_palette_epoch(), 2);
        o.command_palette_epoch = u64::MAX;
        assert_eq!(o.next_command_palette_epoch(), 0, "回绕不溢出");
    }
}
