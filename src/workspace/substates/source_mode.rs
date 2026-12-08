//! 源码模式的同步与后台解析调度状态。
//!
//! 源码编辑器本身（`EditorState` 实体）留在工作区上；这里只放纯数据和调度判断，不依赖 GPUI 就能测。

use std::cell::Cell;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(in crate::workspace) struct SourceModeState {
    /// 源码模式输入防抖序列号（避免逐键全量重解析与推送整文档撤销快照）
    pub(in crate::workspace) sync_seq: u64,
    /// 源码模式后台整篇解析正在跑（同一时间只跑一个）
    pub(in crate::workspace) parse_running: bool,
    /// 后台解析期间赶上一次输入停顿（记下当时的输入序号）：跑完若之后没再输入，立刻用最新源码补一次
    pub(in crate::workspace) parse_pending: Option<u64>,
    /// 上一次后台整篇解析的耗时（持续打字时强制解析的间隔按它放大）
    pub(in crate::workspace) parse_last: Duration,
    /// 源码里第一笔尚未同步进文档的编辑时间（或上次采用过期结果的时间）
    pub(in crate::workspace) unsynced_since: Option<Instant>,
    /// 源码模式上次文档字节长度（用于精确识别单键输入 `</` 触发 HTML 闭合标签自动补全）
    pub(in crate::workspace) prev_len: Cell<usize>,
    /// 源码编辑器已同步的 `(tab_id, doc.revision)`；未改文档反复切源码时跳过冗余 `set_value`
    pub(in crate::workspace) synced_key: Option<(u64, u64)>,
    /// 自上次同步入源码模式后用户是否实际编辑过源码；未编辑时切回 WYSIWYG 跳过整篇重解析
    pub(in crate::workspace) edited_since_sync: bool,
    /// 进入源码模式的时间戳：停留超过 6 秒后延迟释放 WYSIWYG 图片 GPU 纹理，既保短时秒切又不常驻显存/系统内存
    pub(in crate::workspace) mode_entered_at: Option<Instant>,
}

impl SourceModeState {
    /// 记下一次源码编辑，返回这次编辑的输入序号（停顿计时器凭它判断期间有没有再输入）
    pub(in crate::workspace) fn note_edit(&mut self, now: Instant) -> u64 {
        if !self.edited_since_sync {
            self.unsynced_since = Some(now);
        }
        self.edited_since_sync = true;
        self.synced_key = None;
        self.sync_seq = self.sync_seq.wrapping_add(1);
        self.sync_seq
    }

    /// 持续打字（一直等不到 350ms 停顿）时，距第一笔未同步编辑或上次采用过期结果
    /// 已过 max(1s, 2 × 上次解析耗时)，就该强制解析一次，让大纲和统计跟上。
    pub(in crate::workspace) fn parse_due(&self, now: Instant) -> bool {
        let gap = Duration::from_secs(1).max(self.parse_last * 2);
        self.unsynced_since
            .is_some_and(|t| now.saturating_duration_since(t) >= gap)
    }

    /// 决定这次要不要开一个后台解析；要开就记为在跑并返回本次解析对应的输入序号。
    ///
    /// 已切回所见即所得（`wysiwyg`）或源码已全部同步时清掉补跑请求；解析在跑时，
    /// 停顿触发（`force == false`）只记一笔补跑，定时强制触发直接放弃。
    pub(in crate::workspace) fn begin_parse(&mut self, force: bool, wysiwyg: bool) -> Option<u64> {
        if wysiwyg || !self.edited_since_sync {
            self.parse_pending = None;
            return None;
        }
        if self.parse_running {
            if !force {
                self.parse_pending = Some(self.sync_seq);
            }
            return None;
        }
        self.parse_running = true;
        self.parse_pending = None;
        Some(self.sync_seq)
    }

    /// 后台解析回到 UI 线程：记为不在跑，并记下耗时
    pub(in crate::workspace) fn finish_parse(&mut self, elapsed: Duration) {
        self.parse_running = false;
        self.parse_last = elapsed;
    }

    /// 解析结果已采用进文档。期间没有新输入就记为已同步（`synced_key` 为采用后的文档缓存键），
    /// 否则仍记着源码有未同步的编辑，从 `now` 重新计时。
    pub(in crate::workspace) fn mark_adopted(&mut self, seq: u64, synced_key: (u64, u64), now: Instant) {
        if self.sync_seq == seq {
            self.edited_since_sync = false;
            self.synced_key = Some(synced_key);
            self.unsynced_since = None;
        } else {
            self.unsynced_since = Some(now);
        }
    }

    /// 取走补跑请求：停顿之后没再输入（序号没变）才需要立刻补一次解析
    pub(in crate::workspace) fn take_rerun(&mut self) -> bool {
        self.parse_pending.take() == Some(self.sync_seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_edit_starts_unsynced_clock_once() {
        let mut s = SourceModeState {
            synced_key: Some((1, 1)),
            ..Default::default()
        };
        let t0 = Instant::now();
        assert_eq!(s.note_edit(t0), 1);
        assert_eq!(s.unsynced_since, Some(t0));
        assert!(s.edited_since_sync && s.synced_key.is_none());
        let t1 = t0 + Duration::from_millis(50);
        assert_eq!(s.note_edit(t1), 2);
        assert_eq!(s.unsynced_since, Some(t0), "第二笔编辑不重置计时起点");
    }

    #[test]
    fn parse_due_scales_with_last_parse_time() {
        let t0 = Instant::now();
        let mut s = SourceModeState::default();
        assert!(!s.parse_due(t0 + Duration::from_secs(10)), "没有未同步编辑");
        s.unsynced_since = Some(t0);
        assert!(!s.parse_due(t0 + Duration::from_millis(999)));
        assert!(s.parse_due(t0 + Duration::from_secs(1)));
        s.parse_last = Duration::from_millis(1500);
        assert!(!s.parse_due(t0 + Duration::from_millis(2999)));
        assert!(s.parse_due(t0 + Duration::from_secs(3)));
    }

    #[test]
    fn begin_parse_runs_one_at_a_time() {
        let mut s = SourceModeState::default();
        assert_eq!(s.begin_parse(false, false), None, "没编辑过不解析");
        let seq = s.note_edit(Instant::now());
        s.parse_pending = Some(0);
        assert_eq!(s.begin_parse(false, true), None, "所见即所得下不解析");
        assert_eq!(s.parse_pending, None);

        assert_eq!(s.begin_parse(false, false), Some(seq));
        assert!(s.parse_running);
        assert_eq!(s.begin_parse(true, false), None);
        assert_eq!(s.parse_pending, None, "强制触发赶上在跑直接放弃");
        assert_eq!(s.begin_parse(false, false), None);
        assert_eq!(s.parse_pending, Some(seq), "停顿触发赶上在跑记一笔补跑");

        s.finish_parse(Duration::from_millis(300));
        assert!(!s.parse_running);
        assert_eq!(s.parse_last, Duration::from_millis(300));
        assert!(s.take_rerun(), "之后没再输入：补跑");
        assert!(!s.take_rerun(), "补跑请求只取一次");
    }

    #[test]
    fn rerun_skipped_when_typing_continued() {
        let mut s = SourceModeState::default();
        s.note_edit(Instant::now());
        s.begin_parse(false, false);
        s.begin_parse(false, false);
        s.note_edit(Instant::now());
        s.finish_parse(Duration::ZERO);
        assert!(!s.take_rerun());
    }

    #[test]
    fn mark_adopted_syncs_only_without_newer_input() {
        let t0 = Instant::now();
        let mut s = SourceModeState::default();
        let seq = s.note_edit(t0);
        let later = t0 + Duration::from_secs(2);
        s.note_edit(t0 + Duration::from_secs(1));
        s.mark_adopted(seq, (1, 5), later);
        assert!(s.edited_since_sync && s.synced_key.is_none());
        assert_eq!(s.unsynced_since, Some(later), "过期结果从采用时重新计时");

        let seq = s.sync_seq;
        s.mark_adopted(seq, (1, 6), later);
        assert!(!s.edited_since_sync);
        assert_eq!(s.synced_key, Some((1, 6)));
        assert_eq!(s.unsynced_since, None);
    }
}
