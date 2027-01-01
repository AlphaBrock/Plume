//! 编辑器浮动交互层：表格栏、选区格式化条、`/` 斜杠与代码围栏菜单、Emoji 选择器与块级操作菜单。

mod anchor;
mod block_menu;
pub(in crate::workspace) mod diagram_player;
mod emoji_autocomplete;
mod wiki_autocomplete;
mod emoji_picker;
mod floating_bars;
mod footnote_popover;
mod page_viewer;
mod player_viewer;
mod pan_zoom;
pub(in crate::workspace) mod table_viewer;
pub(in crate::workspace) mod image_lightbox;
pub(in crate::workspace) mod slash_menu;
mod upload_layer;
