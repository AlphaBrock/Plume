//! 音视频卡片「转成文字」：启动和取消后台任务、核对让位与取消条件、把结果写进对应标签页。

use std::time::{Duration, Instant};

use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, Window};

use crate::agent::doc_ops::{self, BlockEdit, Layout, Splice};
use crate::agent::tools::block_ref;
use crate::asr::decode::DecodeError;
use crate::asr::models::{self, AsrLanguage};
use crate::asr::transcribe_service::{TranscribeError, TranscribeEvent, TranscribeJob, TranscriptPara};
use crate::markdown::richtext::{LeafAddr, RichDoc};
use crate::media::{image_cache, video_player};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::meeting::format::{TRANSCRIPT_START, format_timestamp};
use crate::workspace::ops::asr_ops::extract_doc_context;
use crate::workspace::types::EditorViewMode;

/// 正在转写（或等模型、等写入）的一张卡片。同一时间只有一个。
pub(in crate::workspace) struct TranscribeTask {
    generation: u64,
    tab_id: u64,
    pub(in crate::workspace) block_id: u64,
    src: String,
    pub(in crate::workspace) lang: AsrLanguage,
    pub(in crate::workspace) phase: TranscribePhase,
}

pub(in crate::workspace) enum TranscribePhase {
    /// 缺模型，等用户下载
    NeedsModel,
    Running(TranscribeProgress),
    /// 已经转完，等文档空出来再写（正在用输入法打字、编辑白板或放映）
    Writing(Vec<TranscriptPara>),
}

pub(in crate::workspace) struct TranscribeProgress {
    job: TranscribeJob,
    done_secs: f64,
    total_secs: Option<f64>,
    pub(in crate::workspace) held: bool,
    /// 实际在转的时间，不含让位
    active: Duration,
    tick: Instant,
}

impl TranscribeProgress {
    /// 已经转出一段了；打开文件、载入模型时还没有。
    pub(in crate::workspace) fn started(&self) -> bool {
        self.done_secs > 0.0
    }

    fn note(&mut self, done_secs: f64, total_secs: Option<f64>) {
        self.active += self.tick.elapsed();
        self.tick = Instant::now();
        (self.done_secs, self.total_secs) = (done_secs, total_secs);
    }

    /// 完成比例；文件没写总长时为 `None`
    pub(in crate::workspace) fn fraction(&self) -> Option<f32> {
        let total = self.total_secs.filter(|t| *t > 0.0)?;
        Some((self.done_secs / total).clamp(0.0, 1.0) as f32)
    }

    pub(in crate::workspace) fn left_secs(&self) -> Option<u64> {
        left_secs(self.active.as_secs_f64(), self.done_secs, self.total_secs?)
    }
}

/// 按目前的速度估算还要多久；刚开始时估不准，不给数
fn left_secs(active: f64, done: f64, total: f64) -> Option<u64> {
    (active >= 3.0 && done >= 10.0).then(|| ((total - done).max(0.0) * active / done).ceil() as u64)
}

/// 转写结果的 Markdown：每段前面带时间
fn transcript_markdown(paras: &[TranscriptPara]) -> String {
    paras
        .iter()
        .map(|p| format!("**[{}]** {}", format_timestamp(p.start_secs), p.text))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// 结果写在哪里：普通文档写在卡片下面，卡片没了就写到文末；会议文档写到文末的单独一节，不碰逐字稿。
fn transcript_splice(
    layout: &Layout<'_>,
    norm: &str,
    card: Option<usize>,
    meeting: bool,
    heading: &str,
    md: &str,
) -> Option<Splice> {
    if meeting || norm.contains(TRANSCRIPT_START) {
        return doc_ops::append_splice(layout, norm, md, Some(heading))
            .or_else(|_| doc_ops::append_splice(layout, norm, &format!("## {heading}\n\n{md}"), None))
            .ok();
    }
    card.and_then(|ix| {
        let r = block_ref(ix, layout.doc.blocks.get(ix)?);
        let edit = BlockEdit::InsertAfter { r, markdown: md.to_string() };
        doc_ops::block_edits_to_splices(layout, norm, &[edit]).ok()?.pop()
    })
    .or_else(|| doc_ops::append_splice(layout, norm, md, None).ok())
}

/// 卡片现在在第几块：先按块 ID 找，文档重新解析过就按地址找
fn card_index(doc: &RichDoc, block_id: u64, src: &str) -> Option<usize> {
    let blocks = &doc.blocks;
    blocks
        .iter()
        .position(|b| b.id() == block_id && b.video_src().as_deref() == Some(src))
        .or_else(|| blocks.iter().position(|b| b.video_src().as_deref() == Some(src)))
}

impl MarkdownWorkspace {
    /// 这张卡片正在转写时的状态
    pub(in crate::workspace) fn transcribing(&self, block_id: u64) -> Option<&TranscribeTask> {
        self.asr.transcribe.as_ref().filter(|t| t.block_id == block_id && t.tab_id == self.active_tab_id())
    }

    /// 网络地址不能转，不显示按钮
    pub(in crate::workspace) fn can_transcribe(src: &str) -> bool {
        !image_cache::is_remote_uri(src)
    }

    pub(in crate::workspace) fn start_transcribe(&mut self, block_id: u64, src: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.asr.transcribe.is_some() || !Self::can_transcribe(&src) {
            return;
        }
        let lang = self.prefs.asr_language;
        self.asr.transcribe = Some(TranscribeTask {
            generation: 0,
            tab_id: self.active_tab_id(),
            block_id,
            src,
            lang,
            phase: TranscribePhase::NeedsModel,
        });
        self.run_transcribe(window, cx);
    }

    /// 模型齐了就开始转；没齐时停在等下载的状态，下载完会再来一次
    pub(in crate::workspace) fn run_transcribe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let hold = self.speech_busy();
        let Some(task) = &mut self.asr.transcribe else {
            return;
        };
        models::refresh_status_cache();
        if !matches!(task.phase, TranscribePhase::NeedsModel) || !models::is_language_ready(task.lang) {
            return;
        }
        let generation = self.asr.transcribe_gen.wrapping_add(1);
        self.asr.transcribe_gen = generation;
        task.generation = generation;
        let (lang, src, tab_id, block_id) = (task.lang, task.src.clone(), task.tab_id, task.block_id);
        let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id) else {
            self.asr.transcribe = None;
            return;
        };
        let doc = self.tab_doc(ix);
        let base_dir = doc.file_path.as_ref().and_then(|p| p.parent()).map(|p| p.to_path_buf()).or_else(|| self.folder_root.clone());
        let context = self
            .prefs
            .asr_context_biasing
            .then(|| extract_doc_context(doc, card_index(doc, block_id, &src).map(LeafAddr::Block)));
        let started = video_player::resolve_local_video_path(&src, base_dir.as_deref())
            .ok_or_else(|| TranscribeError::Decode(DecodeError::Open(src.clone())))
            .and_then(|path| {
                TranscribeJob::start(path, lang, context, hold).map_err(|e| TranscribeError::Other(e.to_string()))
            });
        let (job, mut rx) = match started {
            Ok(started) => started,
            Err(err) => return self.fail_transcribe(err, window, cx),
        };
        // 听写、会议闲置时留着的模型先放掉，免得内存里有两份
        self.unload_asr_if_idle();
        self.unload_meeting_asr_if_idle();
        if let Some(task) = &mut self.asr.transcribe {
            task.phase = TranscribePhase::Running(TranscribeProgress {
                job,
                done_secs: 0.0,
                total_secs: None,
                held: false,
                active: Duration::ZERO,
                tick: Instant::now(),
            });
        }
        cx.spawn_in(window, async move |weak, cx| {
            use futures::StreamExt as _;
            while let Some(ev) = rx.next().await {
                let keep = weak
                    .update_in(cx, |this, window, cx| {
                        let current = this.asr.transcribe.as_ref().is_some_and(|t| t.generation == generation);
                        if current {
                            this.handle_transcribe_event(ev, window, cx);
                        }
                        current
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_transcribe_event(&mut self, ev: TranscribeEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = &mut self.asr.transcribe else {
            return;
        };
        match ev {
            TranscribeEvent::Progress { done_secs, total_secs } => {
                if let TranscribePhase::Running(p) = &mut task.phase {
                    p.note(done_secs, total_secs);
                }
            }
            TranscribeEvent::Held(held) => {
                if let TranscribePhase::Running(p) = &mut task.phase {
                    p.held = held;
                    p.tick = Instant::now();
                }
            }
            TranscribeEvent::Done(paras) if paras.is_empty() => {
                self.asr.transcribe = None;
                window.push_notification(Notification::info(Self::locale(cx).text("asr_tr_no_speech")), cx);
            }
            TranscribeEvent::Done(paras) => {
                task.phase = TranscribePhase::Writing(paras);
                self.write_transcribed(window, cx);
            }
            TranscribeEvent::Failed(TranscribeError::ModelMissing(_)) => task.phase = TranscribePhase::NeedsModel,
            TranscribeEvent::Failed(err) => self.fail_transcribe(err, window, cx),
        }
        cx.notify();
    }

    fn fail_transcribe(&mut self, err: TranscribeError, window: &mut Window, cx: &mut Context<Self>) {
        self.asr.transcribe = None;
        let locale = Self::locale(cx);
        let msg = match err {
            TranscribeError::Decode(DecodeError::Open(reason)) => locale.format("asr_tr_err_open", "reason", &reason),
            TranscribeError::Decode(DecodeError::NoAudio) => locale.text("asr_tr_err_no_audio").to_string(),
            TranscribeError::Decode(DecodeError::Unsupported) => locale.text("asr_tr_err_unsupported").to_string(),
            TranscribeError::Decode(DecodeError::Broken) => locale.text("asr_tr_err_broken").to_string(),
            TranscribeError::ModelMissing(_) => locale.text("asr_err_model_missing").to_string(),
            TranscribeError::Other(detail) => locale.format("asr_err_generic", "detail", &detail),
        };
        window.push_notification(Notification::error(msg), cx);
        cx.notify();
    }

    pub(in crate::workspace) fn cancel_transcribe(&mut self, cx: &mut Context<Self>) {
        self.asr.transcribe = None;
        cx.notify();
    }

    /// 听写、字幕或会议正在用识别模型
    fn speech_busy(&self) -> bool {
        self.asr.is_dictating() || self.asr.stopping || self.meeting.as_ref().is_some_and(|m| m.phase.is_recording())
    }

    /// 每帧核对：标签关了就取消，有人说话就让出模型，等着写入的看看能不能写了。
    pub(in crate::workspace) fn sync_transcribe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let busy = self.speech_busy();
        let Some(task) = &self.asr.transcribe else {
            return;
        };
        if !self.tabs.iter().any(|t| t.id == task.tab_id) {
            self.asr.transcribe = None;
            return;
        }
        match &task.phase {
            TranscribePhase::NeedsModel => {}
            TranscribePhase::Running(p) => {
                p.job.set_hold(busy);
                if p.held && !busy {
                    self.unload_asr_if_idle();
                    self.unload_meeting_asr_if_idle();
                }
            }
            TranscribePhase::Writing(_) => self.write_transcribed(window, cx),
        }
    }

    /// 转写所在的标签不能休眠，否则写回时找不到文档
    pub(in crate::workspace) fn transcribe_tab(&self) -> Option<u64> {
        self.asr.transcribe.as_ref().map(|t| t.tab_id)
    }

    fn write_transcribed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TranscribeTask { phase: TranscribePhase::Writing(paras), tab_id, block_id, src, .. }) = &self.asr.transcribe else {
            return;
        };
        let Some(ix) = self.tabs.iter().position(|t| t.id == *tab_id) else {
            return;
        };
        let active = ix == self.active_tab;
        if active && (self.ime_marked_range.is_some() || self.whiteboard_editor.is_some() || self.presenting()) {
            return;
        }
        let md = transcript_markdown(paras);
        let (block_id, src) = (*block_id, src.clone());
        let meeting = active && self.in_meeting_mode();
        let heading = Self::locale(cx).text("asr_tr_heading");
        if active && self.mode != EditorViewMode::Wysiwyg {
            self.load_parked_source(window, cx);
            let text = self.current_markdown(cx);
            let splice = match Layout::parse(&text) {
                Some(layout) => {
                    let card = card_index(&layout.doc, block_id, &src);
                    transcript_splice(&layout, &text, card, meeting, heading, &md)
                }
                None => Some(Splice { range: text.len()..text.len(), text: format!("\n\n{md}\n") }),
            };
            if let Some(splice) = splice {
                self.splice_source_editor(&text, &[splice], window, cx);
            }
        } else {
            let doc = self.tab_doc(ix);
            let (layout, norm) = Layout::from_doc_ref(doc);
            let splice = transcript_splice(&layout, &norm, card_index(doc, block_id, &src), meeting, heading, &md);
            drop(layout);
            if let Some(splice) = splice {
                let (rebuilt, _, pairs) = doc_ops::rebuild(doc, &norm, &[splice]);
                self.adopt_rebuilt_doc(ix, rebuilt, &pairs, cx);
            }
        }
        self.asr.transcribe = None;
        window.push_notification(Notification::success(Self::locale(cx).text("asr_tr_done_notice")), cx);
        window.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARD: &str = "<audio src=\"a.m4a\" controls></audio>";

    fn insert(md: &str, meeting: bool) -> String {
        let layout = Layout::parse(md).unwrap();
        let card = card_index(&layout.doc, 0, "a.m4a");
        let paras = [
            TranscriptPara { start_secs: 0, text: "第一段。".into() },
            TranscriptPara { start_secs: 3661, text: "第二段。".into() },
        ];
        let splice = transcript_splice(&layout, md, card, meeting, "录音转写", &transcript_markdown(&paras)).unwrap();
        doc_ops::rebuild(&layout.doc, md, &[splice]).1
    }

    #[test]
    fn transcript_goes_right_below_the_card() {
        assert_eq!(
            insert(&format!("# 标题\n\n{CARD}\n\n后面的话\n"), false),
            format!("# 标题\n\n{CARD}\n\n**[00:00]** 第一段。\n\n**[01:01:01]** 第二段。\n\n后面的话\n")
        );
        // 卡片已经删掉：写到文末
        assert!(insert("# 标题\n\n后面的话\n", false).ends_with("后面的话\n\n**[00:00]** 第一段。\n\n**[01:01:01]** 第二段。\n"));
    }

    #[test]
    fn meeting_document_gets_its_own_section() {
        let md = format!("# 周会\n\n{CARD}\n\n{TRANSCRIPT_START}\n## 会议逐字稿\n\n> **[00:10] 我**：好的\n<!-- plume:transcript:end -->\n");
        let out = insert(&md, false);
        assert!(out.starts_with(md.trim_end()), "{out}");
        assert!(out.contains("<!-- plume:transcript:end -->\n\n## 录音转写\n\n**[00:00]** 第一段。"), "{out}");
        // 再转一次接在同一节后面，不覆盖
        let again = insert(&out, false);
        assert_eq!(again.matches("## 录音转写").count(), 1);
        assert_eq!(again.matches("第一段。").count(), 2);
        // 会议页里编辑区只有纪要，也写到文末
        assert!(insert(&format!("# 周会\n\n{CARD}\n\n- 要点\n"), true).contains("- 要点\n\n## 录音转写\n\n"));
    }

    #[test]
    fn remaining_time_needs_some_progress_first() {
        assert_eq!(left_secs(1.0, 20.0, 600.0), None);
        assert_eq!(left_secs(10.0, 100.0, 600.0), Some(50));
        assert_eq!(left_secs(10.0, 700.0, 600.0), Some(0));
    }
}
