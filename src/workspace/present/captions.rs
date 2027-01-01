//! 演示模式的实时字幕：底部让出一条，滚动显示演讲者正在说的话。
//! - 幻灯片在剩下的高度里重新缩放，不会被字幕挡住；工具栏和页码留在两角，字幕在中间；
//! - 只显示、不写进文档，结束放映就丢弃；识别复用编辑器听写的服务（去处是 `DictationTarget::Captions`）。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::h_flex;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FocusHandle, Hsla, IntoElement, MouseButton, ParentElement, SharedString, Styled, StyledText,
    TextRun, Window, div, px,
};

use crate::asr::models::AsrModelId;
use crate::asr::service::DictationError;
use crate::ui::motion;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::ops::asr_ops::combine_partial_text;
use crate::workspace::substates::asr::{AsrDownloadTarget, DictationPhase, DictationTarget};

use super::toolbar::{BAR_COLLAPSED_W, bar_expanded_w, corner_edges};
use super::ViewportLayout;

/// 同时看得见的行数
const LINES: f32 = 2.0;
/// 设计画布（1280×720）上的字号、上下留白
const FONT: f32 = 26.0;
const PAD_Y: f32 = 14.0;
/// 字幕列在设计画布上最宽这么多，再宽眼睛来回跑
const MAX_TEXT_W: f32 = 1040.0;
/// 让开展开的工具栏之后，至少还要剩这么宽；窗口更窄就只让开折叠的胶囊
const MIN_TEXT_W: f32 = 420.0;
/// 一直没有断句时，一行最多接到这么多字
const ROW_CHARS: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq)]
struct StripLayout {
    font: f32,
    line_h: f32,
    pad_y: f32,
    /// 文字列左右各让开多少
    side: f32,
}

impl StripLayout {
    fn new(layout: ViewportLayout) -> Self {
        let font = (FONT * layout.scale).clamp(15.0, 48.0).round();
        let (edge_x, _) = corner_edges(layout.scale);
        let clear = |bar: f32| edge_x + bar + 20.0;
        let side = if layout.canvas_w - clear(bar_expanded_w(true)) * 2.0 >= MIN_TEXT_W {
            clear(bar_expanded_w(true))
        } else {
            clear(BAR_COLLAPSED_W)
        };
        Self {
            font,
            line_h: (font * 1.45).round(),
            pad_y: (PAD_Y * layout.scale).clamp(9.0, 26.0).round(),
            side: side.max((layout.canvas_w - MAX_TEXT_W * layout.scale) / 2.0).round(),
        }
    }

    fn height(&self) -> f32 {
        self.line_h * LINES + self.pad_y * 2.0
    }
}

/// 字幕开着时底部要让出的高度
pub(super) fn strip_height(layout: ViewportLayout) -> f32 {
    StripLayout::new(layout).height()
}

/// 开着的字幕：已经定稿的几句，正在说的那句在 `AsrUiState::reveal` 里
#[derive(Default)]
pub(super) struct Captions {
    rows: Vec<String>,
    /// 已经滚出去、不再保留的行数
    passed: f32,
}

impl Captions {
    fn commit(&mut self, text: &str) {
        match self.rows.last_mut().filter(|row| !row_is_full(row)) {
            Some(row) => *row = combine_partial_text(row, text),
            None => self.rows.push(text.to_string()),
        }
    }

    /// 这一帧要画的各行，和每行里不会再大改的字节数。正在说的字接在没说完的那句后面，
    /// 其中前 `sure` 字节已经校正过一遍。
    fn shown(&self, speaking: &str, sure: usize) -> Vec<(String, usize)> {
        let mut rows: Vec<(String, usize)> = self.rows.iter().map(|row| (row.clone(), row.len())).collect();
        if speaking.is_empty() {
            return rows;
        }
        match rows.last_mut().filter(|(row, _)| !row_is_full(row)) {
            Some((row, settled)) => {
                *row = combine_partial_text(row, speaking);
                // 接起来时中间可能补了空格，从后往前数
                if sure > 0 {
                    *settled = row.len() - speaking.len().saturating_sub(sure);
                }
            }
            None => rows.push((speaking.to_string(), sure.min(speaking.len()))),
        }
        rows
    }

    /// 丢掉早就滚出去的句子（`lines` 是各行折成几行），留两行给正在进行的上移动画。返回一共排到第几行。
    fn trim(&mut self, lines: &mut Vec<f32>) -> f32 {
        while lines.len() > 1 && !self.rows.is_empty() && lines[1..].iter().sum::<f32>() >= LINES * 2.0 {
            self.passed += lines.remove(0);
            self.rows.remove(0);
        }
        self.passed + lines.iter().sum::<f32>()
    }
}

/// 这一行说完了（以句末标点结尾），或者太长了：后面的另起一行
fn row_is_full(row: &str) -> bool {
    row.trim_end().ends_with(['。', '！', '？', '.', '!', '?', '…']) || row.chars().count() >= ROW_CHARS
}

/// 字幕区要说的不是字幕，而是状态：缺模型、正在下载、麦克风打不开
enum Notice {
    NeedsModel,
    Downloading(u8),
    Failed(DictationError),
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn captions_on(&self) -> bool {
        self.presentation.as_ref().is_some_and(|p| p.captions.is_some())
    }

    pub(in crate::workspace) fn toggle_captions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.captions_on();
        let Some(p) = self.presentation.as_mut() else { return };
        p.captions = on.then(Captions::default);
        if on {
            self.start_dictation(window, cx);
        } else {
            self.stop_captions(window, cx);
        }
        cx.notify();
    }

    /// 字幕关掉或放映结束：麦克风马上停，没处理的提示也收起
    pub(super) fn stop_captions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.asr.target != DictationTarget::Captions {
            return;
        }
        self.finish_dictation_in_place(window, cx);
        self.asr.phase = DictationPhase::Idle;
        if self.asr.download_for(DictationTarget::Captions).is_some() {
            self.cancel_asr_download(cx);
        }
    }

    pub(in crate::workspace) fn commit_caption(&mut self, text: &str) {
        if let Some(captions) = self.presentation.as_mut().and_then(|p| p.captions.as_mut()) {
            captions.commit(text);
        }
    }

    fn caption_notice(&self) -> Option<Notice> {
        if let Some(download) = self.asr.download_for(DictationTarget::Captions) {
            return Some(Notice::Downloading(download.pct));
        }
        match &self.asr.phase {
            DictationPhase::NeedsModel(_) => Some(Notice::NeedsModel),
            DictationPhase::Error(err) => Some(Notice::Failed(err.clone())),
            _ => None,
        }
    }

    /// 字幕区本身，排在幻灯片下面。鼠标事件照旧由上面的输入层接：点这里也翻页。
    pub(super) fn render_captions(
        &mut self,
        pal: Palette,
        layout: ViewportLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.captions_on() {
            return None;
        }
        let strip = StripLayout::new(layout);
        let locale = Self::locale(cx);
        let base = div()
            .relative()
            .flex_none()
            .w_full()
            .h(px(strip.height()))
            .bg(pal.paper_bg)
            .border_t_1()
            .border_color(pal.subtle_border);
        if self.caption_notice().is_some() {
            return Some(base.into_any_element());
        }

        let speaking = self.asr.reveal.visible_text().to_string();
        let sure = match &self.asr.phase {
            DictationPhase::Listening { preview_open, .. } => preview_open.len(),
            _ => 0,
        };
        let captions = self.presentation.as_mut()?.captions.as_mut()?;
        let rows = captions.shown(&speaking, sure);
        if rows.is_empty() {
            let hint = match &self.asr.phase {
                DictationPhase::LoadingModel(lang) => locale.format("asr_bar_loading", "lang", &lang.short_label()),
                _ => locale.text("asr_bar_listening").to_string(),
            };
            return Some(
                base.child(
                    h_flex()
                        .size_full()
                        .px(px(strip.side))
                        .justify_center()
                        .text_size(px((strip.font * 0.72).round()))
                        .text_color(pal.text_dimmed)
                        .child(hint),
                )
                .into_any_element(),
            );
        }

        // 先算出每句折成几行，才知道要往上滚多少；算和画用同一份字体设置
        let width = (layout.canvas_w - strip.side * 2.0).max(80.0);
        let run = |len: usize, color: Hsla| TextRun {
            len,
            font: theme::ui_font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let mut lines = Vec::with_capacity(rows.len());
        let mut texts = Vec::with_capacity(rows.len());
        for (row, settled) in rows {
            let runs: Vec<TextRun> = [run(settled, pal.text), run(row.len() - settled, pal.text_muted)]
                .into_iter()
                .filter(|run| run.len > 0)
                .collect();
            let row = SharedString::from(row);
            let count = window
                .text_system()
                .shape_text(row.clone(), px(strip.font), &runs, Some(px(width)), None)
                .map_or(1, |shaped| shaped.iter().map(|line| line.wrap_boundaries().len() + 1).sum());
            lines.push(count as f32);
            texts.push(StyledText::new(row).with_runs(runs));
        }
        let before = lines.len();
        let last_line = captions.trim(&mut lines);
        texts.drain(..before - lines.len());
        let top_line = last_line - lines.iter().sum::<f32>();

        // 新的一行出现时，旧的平滑往上走
        let scroll = motion::spring_px(
            "present-caption-scroll",
            (last_line - LINES).max(0.0) * strip.line_h,
            motion::REVEAL_OPEN_SPRING,
            window,
            cx,
        );
        Some(
            base.child(
                div()
                    .absolute()
                    .top(px(strip.pad_y))
                    .left(px(strip.side))
                    .w(px(width))
                    .h(px(strip.line_h * LINES))
                    .overflow_hidden()
                    .child(motion::offset(
                        0.0,
                        top_line * strip.line_h - scroll,
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .w_full()
                            .font(theme::ui_font())
                            .text_size(px(strip.font))
                            .line_height(px(strip.line_h))
                            .children(texts.into_iter().map(|text| div().w_full().child(text))),
                    )),
            )
            .into_any_element(),
        )
    }

    /// 字幕区里的提示和按钮：要点得到，所以画在输入层上面。
    pub(super) fn render_caption_notice(
        &self,
        pal: Palette,
        layout: ViewportLayout,
        focus: &FocusHandle,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.captions_on() {
            return None;
        }
        let notice = self.caption_notice()?;
        let strip = StripLayout::new(layout);
        let locale = Self::locale(cx);
        let button = |id: &'static str, label: &'static str| Button::new(id).h(px(32.)).px(px(14.)).rounded_full().label(label);
        let (text, action) = match notice {
            Notice::NeedsModel => {
                let lang = self.prefs.asr_language;
                let size = lang.model_id().approx_download_mib() + AsrModelId::SileroVad.approx_download_mib();
                let focus = focus.clone();
                let download = button("present-caption-download", locale.text("asr_bar_download_btn")).primary().on_click(
                    cx.listener(move |this, _, window, cx| {
                        window.focus(&focus, cx);
                        #[cfg(windows)]
                        this.start_download_asr_models(AsrDownloadTarget::Language(lang), Some(lang), window, cx);
                    }),
                );
                (locale.format("asr_bar_need_model", "size", &format!("{size:.0}")), Some(download))
            }
            Notice::Downloading(pct) => {
                let focus = focus.clone();
                let cancel = button("present-caption-cancel", locale.text("cancel")).outline().on_click(cx.listener(
                    move |this, _, window, cx| {
                        window.focus(&focus, cx);
                        this.cancel_asr_download(cx);
                    },
                ));
                (locale.format("asr_bar_downloading", "pct", &pct.to_string()), Some(cancel))
            }
            Notice::Failed(DictationError::PermissionDenied) => {
                let open = button("present-caption-privacy", locale.text("asr_open_mic_privacy")).primary().on_click(
                    cx.listener(|_, _, _, _| {
                        #[cfg(windows)]
                        crate::platform::audio::open_microphone_privacy_settings();
                    }),
                );
                (locale.text("asr_err_permission").to_string(), Some(open))
            }
            Notice::Failed(DictationError::NoMicrophone) => (locale.text("asr_err_no_mic").to_string(), None),
            Notice::Failed(DictationError::ModelMissing(_)) => (locale.text("asr_err_model_missing").to_string(), None),
            Notice::Failed(DictationError::Other(detail)) => (locale.format("asr_err_generic", "detail", &detail), None),
        };
        Some(
            h_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(strip.height()))
                .px(px(strip.side))
                .items_center()
                .justify_center()
                .gap(px(14.))
                .font(theme::ui_font())
                .text_size(px((strip.font * 0.72).round().max(13.0)))
                .text_color(pal.text_muted)
                .child(div().min_w_0().child(text))
                .children(action.map(|action| {
                    div()
                        .id("present-caption-action")
                        .flex_none()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(action)
                }))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::compute_viewport_layout;
    use super::*;

    #[test]
    fn strip_leaves_most_of_the_screen_and_clears_the_corners() {
        for (w, h) in [(1920.0, 1080.0), (1504.0, 1003.0), (1024.0, 768.0), (2560.0, 1080.0), (900.0, 600.0)] {
            let layout = compute_viewport_layout(w, h);
            let strip = StripLayout::new(layout);
            assert!(strip.height() < h * 0.2, "{w}x{h}: {}", strip.height());
            assert!(w - strip.side * 2.0 >= MIN_TEXT_W, "{w}x{h}: {}", strip.side);
            let (edge_x, _) = corner_edges(layout.scale);
            assert!(strip.side > edge_x + BAR_COLLAPSED_W);
        }
    }

    #[test]
    fn sentences_get_their_own_row_and_unfinished_ones_go_on() {
        let mut captions = Captions::default();
        captions.commit("大家好。");
        captions.commit("今天讲三件事，");
        captions.commit("第一件是字幕。");
        assert_eq!(captions.rows, ["大家好。", "今天讲三件事，第一件是字幕。"]);
        // 正在说的另起一行
        assert_eq!(captions.shown("第二", 0).last(), Some(&("第二".to_string(), 0)));
        assert_eq!(captions.shown("第二", 3).last(), Some(&("第二".to_string(), 3)));
        assert_eq!(captions.shown("第二", 30).last(), Some(&("第二".to_string(), 6)));
        captions.commit("第二件，");
        // 接在没说完的那句后面，前半句仍是定稿的
        assert_eq!(captions.shown("是白板", 0).last(), Some(&("第二件，是白板".to_string(), "第二件，".len())));
        assert_eq!(captions.shown("是白板", 3).last(), Some(&("第二件，是白板".to_string(), "第二件，是".len())));
    }

    #[test]
    fn old_rows_are_dropped_without_moving_the_rest() {
        let mut captions = Captions::default();
        for i in 0..6 {
            captions.commit(&format!("第{i}句。"));
        }
        let mut lines = vec![1.0, 2.0, 1.0, 1.0, 1.0, 1.0];
        let total: f32 = lines.iter().sum();
        assert_eq!(captions.trim(&mut lines), total);
        assert_eq!(lines, [1.0; 4]);
        assert_eq!(captions.rows.first().map(String::as_str), Some("第2句。"));
        // 再算一次不变
        assert_eq!(captions.trim(&mut lines), total);
    }
}
