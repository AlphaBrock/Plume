//! `MarkdownWorkspace` 拆出的子状态：每组字段一个结构体，纯逻辑方法只拿 `&mut` 子状态，
//! 不依赖 GPUI 就能单测。GPUI 实体（输入框、编辑器）仍留在工作区上。

pub(in crate::workspace) mod agent;
pub(in crate::workspace) mod asr;
mod doc_view_cache;
mod find;
mod footnote_hover;
mod global_search;
mod git_history;
mod history;
mod sync;
mod spell;
mod home_settings;
mod image_uploads;
mod links;
mod memory_lifecycle;
mod overlay;
mod release_notes;
mod source_mode;
mod zoom;

pub(in crate::workspace) use agent::AgentUiState;
pub(in crate::workspace) use asr::AsrUiState;
pub(in crate::workspace) use doc_view_cache::{BlockCounts, DocViewCache, memo};
pub(in crate::workspace) use find::{CodeFindState, FindState};
pub(in crate::workspace) use footnote_hover::FootnoteHoverState;
pub(in crate::workspace) use global_search::{GlobalSearchRow, GlobalSearchState, PendingSearchJump, SearchPreview, SearchQuery};
pub(in crate::workspace) use home_settings::HomeSettingsState;
pub(in crate::workspace) use git_history::{CancelOnDrop, CommitLog, FileLog, GitSection};
pub(in crate::workspace) use history::{DiffRow, HistoryDiff, HistoryState, HistoryTab};
pub(in crate::workspace) use sync::{
    Compare, CompareRow, Job, JobKind, SyncState, SyncTab, TextCompare, compare_rows,
};
pub(in crate::workspace) use spell::{PageKey, PageWord, SpellState};
pub(in crate::workspace) use image_uploads::{AutoUpload, BatchResult, ImageUpload, ImageUploads, SHOW_DELAY, UploadOrigin, UploadPhase};
pub(in crate::workspace) use links::{LinksState, WikiAutocomplete, WikiSuggestion};
pub(in crate::workspace) use memory_lifecycle::{
    ANIMATION_DEFER_RETRY, MAX_ANIMATION_RETRIES, MemoryLifecycleState,
    OVERGROWN_GLYPH_ATLAS_BYTES, ReclaimTier,
};
pub(in crate::workspace) use overlay::OverlayState;
pub(in crate::workspace) use release_notes::{NotesRow, NotesStep, ReleaseNotesState};
pub(in crate::workspace) use source_mode::{
    ParkedSourceView, SourceModeState, jump_beacon_intensity, rescaled_source_scroll,
    resolve_source_outline_heading,
    source_beacon_line_decoration_provider,
};
pub(in crate::workspace) use zoom::ZoomState;
