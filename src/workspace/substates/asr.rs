//! 编辑器内实时语音听写与模型管理的纯 UI 状态（不依赖 GPUI，可直接单元测试）。

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::asr::models::{AsrLanguage, AsrModelId};
use crate::asr::service::DictationError;
use crate::markdown::richtext::LeafAddr;
use crate::workspace::chrome::audio_meter::AudioLevelMeter;
use crate::workspace::meeting::state::StreamReveal;
use crate::workspace::ops::transcribe_ops::TranscribeTask;

#[cfg(windows)]
use crate::platform::audio::AudioDeviceInfo;

/// 听写的文字去哪里。编辑器、白板、放映字幕共用一个听写服务，同一时间只有一处在用。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::workspace) enum DictationTarget {
    #[default]
    Document,
    Whiteboard,
    /// 只显示在放映页底部，不写进文档
    Captions,
}

/// 实时听写当前所处阶段。
#[derive(Clone, Debug, Default)]
pub(in crate::workspace) enum DictationPhase {
    #[default]
    Idle,
    /// 所需模型尚未下载，浮条原地提示一键下载或前往设置
    NeedsModel(AsrLanguage),
    /// 后台正在流式加载 `.tzf` + `silero_vad.onnx`
    LoadingModel(AsrLanguage),
    /// 麦克风已开启、正在识别
    Listening {
        lang: AsrLanguage,
        paused: bool,
        /// 实时麦克风对数感知电平包络与 5 格滚动频谱历史
        meter: AudioLevelMeter,
        /// 源码模式下用于在底部胶囊展示实时未定稿文本预览
        preview_open: String,
        preview_tail: String,
    },
    /// 听写出错（权限被拒 / 无麦克风 / 加载失败等）
    Error(DictationError),
}

impl DictationPhase {
    pub(in crate::workspace) fn is_active(&self) -> bool {
        matches!(self, Self::LoadingModel(_) | Self::Listening { .. })
    }

    pub(in crate::workspace) fn bar_visible(&self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// 绑定在文档叶子上的听写锚点：用于检测用户在听写中途手动移动光标/编辑文档/切换标签，防止越界覆盖。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) struct DictationAnchor {
    pub(in crate::workspace) tab_id: u64,
    pub(in crate::workspace) leaf: LeafAddr,
    /// 当前未定稿 `Partial` 在渲染文本里的 UTF-8 字节区间（`None` 表示当前没有未定稿文字）
    pub(in crate::workspace) marked_range: Option<Range<usize>>,
    /// 未定稿区间里的字数：锚点失配后这些字留在原处，之后只写新增部分
    pub(in crate::workspace) marked_chars: usize,
    /// 上一次听写写入后的 `doc.revision`，用来检测外部编辑冲突
    pub(in crate::workspace) doc_revision: u64,
}

impl DictationAnchor {
    /// 判断当前文档状态是否仍与听写锚点一致（未被用户手工改坏或切走标签）。
    pub(in crate::workspace) fn matches(
        &self,
        tab_id: u64,
        cursor_leaf: Option<LeafAddr>,
        doc_revision: u64,
    ) -> bool {
        self.tab_id == tab_id && cursor_leaf == Some(self.leaf) && self.doc_revision == doc_revision
    }
}

/// 去掉开头 `n` 个字符后剩下的部分。
pub(in crate::workspace) fn skip_chars(text: &str, n: usize) -> &str {
    text.char_indices().nth(n).map_or("", |(ix, _)| &text[ix..])
}

/// 模型下载任务目标（单个模型文件，或某个语种的完整包）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum AsrDownloadTarget {
    Single(AsrModelId),
    Language(AsrLanguage),
}

/// 进行中的模型下载状态。
#[derive(Clone, Debug)]
pub(in crate::workspace) struct AsrDownloadState {
    pub(in crate::workspace) target: AsrDownloadTarget,
    pub(in crate::workspace) pct: u8,
    pub(in crate::workspace) cancel: Arc<AtomicBool>,
    /// 若是从编辑区听写浮条发起的下载，完成后自动回到听写
    pub(in crate::workspace) auto_start_lang: Option<AsrLanguage>,
    /// 发起下载时听写的去处，完成后回到同一处
    pub(in crate::workspace) auto_target: DictationTarget,
}

/// 退场淡出时保留的浮条最后一帧快照。
#[derive(Clone, Debug)]
pub(in crate::workspace) struct DictationBarSnapshot {
    pub(in crate::workspace) phase: DictationPhase,
    pub(in crate::workspace) downloading_pct: Option<u8>,
}

/// 挂在 `MarkdownWorkspace` 上的语音识别 UI 状态集合。
#[derive(Default)]
pub(in crate::workspace) struct AsrUiState {
    pub(in crate::workspace) phase: DictationPhase,
    /// `phase` 说的是哪一处的听写
    pub(in crate::workspace) target: DictationTarget,
    pub(in crate::workspace) anchor: Option<DictationAnchor>,
    /// 当前这句话已经固化在别处的字数（听写途中移动过光标或改过文档）
    pub(in crate::workspace) solidified_chars: usize,
    /// 已手动停止、还在等末句定稿：只收 `Commit` 与 `Stopped`
    pub(in crate::workspace) stopping: bool,
    /// 行内听写单调逐字流式吐字状态（与会议模式共用同一套严格不回退状态机）
    pub(in crate::workspace) reveal: StreamReveal,
    pub(in crate::workspace) stream_ticker_running: bool,
    /// 每次启动或终止会话递增，丢弃迟到的异步事件
    pub(in crate::workspace) session_gen: u64,
    /// 浮条退场淡出期间保留的快照
    pub(in crate::workspace) bar_last: Option<DictationBarSnapshot>,
    /// 从编辑区点击「语音设置」跳入设置页时记为 true，供设置页显示「返回编辑区」
    pub(in crate::workspace) return_to_editor: bool,
    /// 后台模型下载任务状态
    pub(in crate::workspace) download: Option<AsrDownloadState>,
    pub(in crate::workspace) download_error: Option<String>,
    /// 正在「转成文字」的音视频卡片
    pub(in crate::workspace) transcribe: Option<TranscribeTask>,
    /// 每次开始转写递增，丢弃旧任务迟到的事件
    pub(in crate::workspace) transcribe_gen: u64,
    /// 麦克风设备枚举缓存（打开语音设置页时在后台刷新一次）
    #[cfg(windows)]
    pub(in crate::workspace) mic_devices: Option<Vec<AudioDeviceInfo>>,
    #[cfg(windows)]
    pub(in crate::workspace) mic_refreshing: bool,
}

impl AsrUiState {
    pub(in crate::workspace) fn is_dictating(&self) -> bool {
        self.phase.is_active()
    }

    /// 清掉一次听写的写入状态。
    pub(in crate::workspace) fn reset_writing(&mut self) {
        self.anchor = None;
        self.solidified_chars = 0;
        self.stopping = false;
        self.reveal = StreamReveal::default();
        self.stream_ticker_running = false;
    }

    pub(in crate::workspace) fn next_session_gen(&mut self) -> u64 {
        self.session_gen = self.session_gen.wrapping_add(1);
        self.session_gen
    }

    /// 在 `target` 那一处发起、下好就开始听写的下载。
    pub(in crate::workspace) fn download_for(&self, target: DictationTarget) -> Option<&AsrDownloadState> {
        self.download
            .as_ref()
            .filter(|d| d.auto_start_lang.is_some() && d.auto_target == target)
    }

    pub(in crate::workspace) fn bar_should_show(&self, target: DictationTarget) -> bool {
        (self.target == target && self.phase.bar_visible()) || self.download_for(target).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_detects_tab_leaf_and_revision_drift() {
        let a = DictationAnchor {
            tab_id: 3,
            leaf: LeafAddr::Block(2),
            marked_range: Some(4..12),
            marked_chars: 8,
            doc_revision: 10,
        };
        assert!(a.matches(3, Some(LeafAddr::Block(2)), 10));
        assert!(!a.matches(4, Some(LeafAddr::Block(2)), 10));
        assert!(!a.matches(3, Some(LeafAddr::Block(5)), 10));
        assert!(!a.matches(3, Some(LeafAddr::Block(2)), 11));
        assert!(!a.matches(3, None, 10));
    }

    #[test]
    fn skip_chars_respects_char_boundaries() {
        assert_eq!(skip_chars("今天开会", 2), "开会");
        assert_eq!(skip_chars("今天开会", 0), "今天开会");
        assert_eq!(skip_chars("今天", 5), "");
    }

    #[test]
    fn session_gen_monotonically_advances() {
        let mut st = AsrUiState::default();
        let g1 = st.next_session_gen();
        let g2 = st.next_session_gen();
        assert_ne!(g1, g2);
        assert!(!st.is_dictating());
        assert!(!st.bar_should_show(DictationTarget::Document));
    }

    #[test]
    fn bar_shows_only_where_dictation_was_started() {
        let st = AsrUiState {
            phase: DictationPhase::NeedsModel(AsrLanguage::ALL[0]),
            target: DictationTarget::Whiteboard,
            ..Default::default()
        };
        assert!(st.bar_should_show(DictationTarget::Whiteboard));
        assert!(!st.bar_should_show(DictationTarget::Document));
    }
}
