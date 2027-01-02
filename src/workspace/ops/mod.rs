//! 工作区核心操作：文件与导出、媒体导入、目录树增删改、滚动控制、块拖拽与表格交互。

pub(in crate::workspace) mod agent_ops;
pub(in crate::workspace) mod asr_ops;
pub(in crate::workspace) mod block_drag;
mod export_ops;
pub(in crate::workspace) mod file_ops;
pub(in crate::workspace) mod git_history_ops;
pub(in crate::workspace) mod global_search_ops;
pub(in crate::workspace) mod history_ops;
pub(in crate::workspace) mod sync_ops;
pub(in crate::workspace) mod home_ops;
pub(in crate::workspace) mod link_ops;
pub(in crate::workspace) mod media_ops;
pub(in crate::workspace) mod scroll;
pub(in crate::workspace) mod table_drag;
pub(in crate::workspace) mod spell_ops;
pub(in crate::workspace) mod table_ui;
pub(in crate::workspace) mod transcribe_ops;
pub(in crate::workspace) mod tree_ops;
pub(in crate::workspace) mod upload_ops;
pub(in crate::workspace) mod whiteboard_ops;
pub(in crate::workspace) mod zoom;
