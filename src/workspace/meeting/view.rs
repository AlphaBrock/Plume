//! 会议模式独立页面渲染（响应式双栏 + 实时逐字稿卡片流 + 底部双轨控制条）：
//! - 宽屏（≥ 960 px）：左栏嵌入原生 Markdown 纪要编辑器（默认 55%），中间可拖拽分割线，右栏 45% 实时逐字稿；
//! - 窄屏（< 960 px）：顶部 `[ 笔记 | 逐字稿 ]` 分段切换，看笔记时底部保留 1 行紧凑实时字幕条；
//! - 遵循 `docs/DESIGN.md` 单一强调色、简洁卡片层次与克制控件密度规范。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, HighlightStyle, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, ScrollEvent, Styled, StyledText, TestSupportExt,
    Window, div, px, relative, transparent_black,
};

use crate::asr::engine::MeetingTrack;
use crate::asr::meeting_service::RemoteAudioTarget;
use crate::asr::models::{self, AsrLanguage};
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::audio_meter::{
    render_audio_meter, render_live_dot, render_mini_stream_wave,
};
use crate::workspace::chrome::menu::{MenuEntry, menu_key};
use crate::workspace::chrome::top_bar::TOP_BAR_HEIGHT;
use crate::workspace::meeting::format::format_timestamp;
use crate::workspace::meeting::state::{
    LivePartial, MeetingNarrowTab, MeetingPhase, MeetingSession, StreamReveal, TranscriptEntry,
};
use crate::workspace::types::lucide_icon;

/// 宽屏左右双栏与窄屏分段切换的分界宽度（px）。
const NARROW_BREAKPOINT: f32 = 960.0;

/// 将进程展示名压缩为底栏胶囊友好的短标签（完整名称保留在 Tooltip 与下拉菜单里）。
fn compact_process_label(full: &str) -> String {
    let trimmed = full.trim();
    if trimmed.contains("Chrome") {
        return "Chrome".into();
    }
    if trimmed.contains("Edge") {
        return "Edge".into();
    }
    if trimmed.contains("腾讯会议") || trimmed.contains("Tencent") {
        return "腾讯会议".into();
    }
    if trimmed.contains("Teams") {
        return "Teams".into();
    }
    if trimmed.contains("Zoom") {
        return "Zoom".into();
    }
    if trimmed.contains("飞书") || trimmed.contains("Feishu") || trimmed.contains("Lark") {
        return "飞书".into();
    }
    if trimmed.contains("钉钉") || trimmed.contains("DingTalk") {
        return "钉钉".into();
    }
    if trimmed.contains("Discord") {
        return "Discord".into();
    }
    if trimmed.contains("WeChat") || trimmed.contains("微信") {
        return "微信".into();
    }
    if trimmed == "System Audio" {
        return "系统".into();
    }
    if trimmed == "Communications" {
        return "通信".into();
    }
    let before_paren = trimmed.split('(').next().unwrap_or(trimmed).trim();
    if before_paren.chars().count() <= 10 {
        before_paren.to_string()
    } else {
        let mut s: String = before_paren.chars().take(9).collect();
        s.push('…');
        s
    }
}

/// 类 LLM 流式逐字文本渲染：
/// - `settled_prefix_bytes` 之前（`open` 二遍确认句）用实墨色 `base_color`；
/// - `settled_prefix_bytes` 之后（`tail` 一遍流式最新猜词）用柔和次色 `tail_color`；
/// - 刚吐出的末尾 2–4 字柔和渐显，尾部内联强调色流式光标 `▍`。
fn render_streaming_text(
    reveal: &StreamReveal,
    settled_prefix_bytes: Option<usize>,
    show_caret: bool,
    base_color: Hsla,
    tail_color: Hsla,
    accent: Hsla,
) -> AnyElement {
    let (settled, fresh) = reveal.visible_slices();
    let vis_len = settled.len() + fresh.len();
    let open_end = settled_prefix_bytes.map_or(vis_len, |b| b.min(vis_len));
    if fresh.is_empty() && !show_caret && !reveal.is_streaming() && open_end >= vis_len {
        return div().w_full().child(reveal.target.clone()).into_any_element();
    }
    let mut display = String::with_capacity(vis_len + 6);
    display.push_str(settled);
    let fresh_start = display.len();
    display.push_str(fresh);
    let fresh_end = display.len();

    let mut highlights = Vec::new();
    // 1. 流式未确认尾部（`tail`）采用柔和次墨色，直观区分「已二遍确认」与「正在边听边猜」
    if open_end < fresh_start {
        highlights.push((
            open_end..fresh_start,
            HighlightStyle {
                color: Some(tail_color),
                ..Default::default()
            },
        ));
    }
    // 2. 刚刚吐出的 2–4 个新字柔光渐显
    if fresh_end > fresh_start {
        let fade = (1.0 - (reveal.fresh_ttl as f32 * 0.14)).clamp(0.45, 1.0);
        let tip_base = if fresh_start >= open_end {
            tail_color
        } else {
            base_color
        };
        highlights.push((
            fresh_start..fresh_end,
            HighlightStyle {
                color: Some(tip_base.opacity(fade)),
                ..Default::default()
            },
        ));
    }
    if show_caret {
        if !display.is_empty() {
            display.push(' ');
        }
        let caret_start = display.len();
        display.push('▍');
        highlights.push((
            caret_start..display.len(),
            HighlightStyle {
                color: Some(accent.opacity(0.85)),
                ..Default::default()
            },
        ));
    }
    StyledText::new(display)
        .with_highlights(highlights)
        .into_any_element()
}

impl MarkdownWorkspace {
    /// 将原生 `editor_column` 包裹为会议模式响应式页面（左纪要 / 右实时逐字稿 + 底部双轨控制条）。
    pub(in crate::workspace) fn render_meeting_layout(
        &self,
        editor_column: AnyElement,
        pal: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(m) = self.meeting.as_ref() else {
            return editor_column;
        };
        let locale = Self::locale(cx);
        let viewport_w = f32::from(window.viewport_size().width);
        let is_narrow = viewport_w < NARROW_BREAKPOINT;

        let header = self.render_meeting_header(m, is_narrow, pal, locale, window, cx);
        let control_bar = self.render_meeting_control_bar(m, pal, locale, cx);
        let transcript_pane = self.render_meeting_transcript_pane(m, pal, locale, window, cx);

        let main_body: AnyElement = if is_narrow {
            let reduce = cx.reduce_motion();
            let narrow_inner: AnyElement = match m.narrow_tab {
                MeetingNarrowTab::Notes => {
                    let caption = m.latest_live_caption().map(|(spk, text)| {
                        h_flex()
                            .id("meeting-live-caption")
                            .w_full()
                            .h(px(36.))
                            .px(px(14.))
                            .gap(px(8.))
                            .items_center()
                            .bg(pal.home_canvas_bg)
                            .border_t_1()
                            .border_color(pal.subtle_border)
                            .cursor_pointer()
                            .test_support()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(m) = &mut this.meeting {
                                    m.select_narrow_tab(MeetingNarrowTab::Transcript);
                                    cx.notify();
                                }
                            }))
                            .child(render_live_dot("meeting-narrow-dot", true, false, reduce, pal))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.accent)
                                    .child(spk),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(pal.text_muted)
                                    .child(text),
                            )
                    });
                    v_flex()
                        .size_full()
                        .min_h_0()
                        .min_w_0()
                        .child(div().flex_1().w_full().min_h_0().min_w_0().child(editor_column))
                        .when_some(caption, |d, c| d.child(c))
                        .into_any_element()
                }
                MeetingNarrowTab::Transcript => transcript_pane,
            };
            let animated: AnyElement = if m.narrow_tab_epoch > 0 {
                motion::animate_view_dir(
                    div().size_full().min_h_0().min_w_0().child(narrow_inner),
                    ("meeting-narrow-view", m.narrow_tab_epoch),
                    m.narrow_tab_dir,
                )
                .into_any_element()
            } else {
                narrow_inner
            };
            div()
                .flex_1()
                .w_full()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .child(animated)
                .into_any_element()
        } else {
            let split_ratio = m.split_ratio.clamp(0.35, 0.72);
            let resizing = m.resizing_split;
            h_flex()
                .flex_1()
                .w_full()
                .min_h_0()
                .min_w_0()
                .child(
                    div()
                        .w(relative(split_ratio))
                        .h_full()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(editor_column),
                )
                .child(
                    div()
                        .id("meeting-split-handle")
                        .flex_none()
                        .w(px(8.))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(pal.home_canvas_bg)
                        .border_l_1()
                        .border_color(pal.subtle_border)
                        .cursor_col_resize()
                        .test_support()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                if let Some(m) = &mut this.meeting {
                                    m.resizing_split = true;
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w(px(3.))
                                .h(px(36.))
                                .rounded_full()
                                .bg(if resizing {
                                    pal.accent.opacity(0.8)
                                } else {
                                    pal.border
                                })
                                .hover(move |s| s.bg(pal.accent.opacity(0.65))),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .child(transcript_pane),
                )
                .into_any_element()
        };

        v_flex()
            .id("meeting-workspace-root")
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(pal.paper_bg)
            .pt(px(TOP_BAR_HEIGHT))
            .test_support()
            .child(header)
            .child(main_body)
            .child(control_bar)
            .into_any_element()
    }

    fn render_meeting_header(
        &self,
        m: &MeetingSession,
        is_narrow: bool,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let recording = matches!(m.phase, MeetingPhase::Recording { paused: false, .. });
        let paused = m.phase.is_paused();
        let reduce = cx.reduce_motion();
        let locked_audio_toggle = m.phase.is_recording();
        let title = self.document_title(locale);
        let elapsed = format_timestamp(m.elapsed_secs);

        let left = h_flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .child(render_live_dot("meeting-hdr-dot", recording, paused, reduce, pal))
            .child(
                div()
                    .min_w_0()
                    .max_w(px(260.))
                    .truncate()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text)
                    .child(title),
            )
            .child(
                div()
                    .px(px(9.))
                    .py(px(3.))
                    .rounded_full()
                    .bg(pal.muted_surface)
                    .text_size(px(12.))
                    .font(theme::mono_font())
                    .text_color(pal.text_muted)
                    .child(elapsed),
            );

        let narrow_tabs = is_narrow.then(|| {
            const TAB_W: f32 = 74.0;
            const TAB_H: f32 = 28.0;
            const TAB_GAP: f32 = 2.0;
            let active_ix = match m.narrow_tab {
                MeetingNarrowTab::Notes => 0usize,
                MeetingNarrowTab::Transcript => 1usize,
            };
            // 对齐全站 Traveling Lens 弹簧滑动胶囊（`motion::LENS_SPRING`）与全局 32px 分段控件高度
            let lens_x = motion::spring_px(
                "meeting-narrow-lens-x",
                active_ix as f32 * motion::lens_pitch(TAB_W, TAB_GAP, window),
                motion::LENS_SPRING,
                window,
                cx,
            );
            let tab_btn = |id: &'static str,
                           label: &'static str,
                           active: bool,
                           target: MeetingNarrowTab| {
                h_flex()
                    .id(id)
                    .w(px(TAB_W))
                    .h(px(TAB_H))
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .bg(transparent_black())
                    .text_color(if active { pal.text } else { pal.text_muted })
                    .test_support()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(m) = &mut this.meeting {
                            m.select_narrow_tab(target);
                            cx.notify();
                        }
                    }))
                    .child(label)
            };
            div().p(px(2.)).rounded_full().bg(pal.muted_surface).child(
                h_flex()
                    .relative()
                    .items_center()
                    .gap(px(TAB_GAP))
                    .child(motion::offset(
                        lens_x,
                        0.0,
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .w(px(TAB_W))
                            .h(px(TAB_H))
                            .rounded_full()
                            .bg(pal.paper_bg)
                            .border_1()
                            .border_color(pal.subtle_border),
                    ))
                    .child(tab_btn(
                        "meeting-narrow-notes",
                        locale.text("meeting_tab_notes"),
                        m.narrow_tab == MeetingNarrowTab::Notes,
                        MeetingNarrowTab::Notes,
                    ))
                    .child(tab_btn(
                        "meeting-narrow-transcript",
                        locale.text("meeting_tab_transcript"),
                        m.narrow_tab == MeetingNarrowTab::Transcript,
                        MeetingNarrowTab::Transcript,
                    )),
            )
        });

        let right = h_flex()
            .items_center()
            .gap(px(12.))
            .flex_none()
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(if locked_audio_toggle {
                                pal.text_dimmed
                            } else {
                                pal.text_muted
                            })
                            .child(locale.text("meeting_save_audio_short")),
                    )
                    .child(
                        Switch::new("meeting-save-audio-toggle")
                            .small()
                            .checked(m.save_audio)
                            .on_change(cx.listener(|this, _, _, cx| {
                                this.meeting_toggle_save_audio(cx);
                            })),
                    ),
            )
            .child(
                Button::new("meeting-exit-btn")
                    .outline()
                    .h(px(32.))
                    .px(px(12.))
                    .rounded_full()
                    .icon(lucide_icon("icons/x.svg"))
                    .label(locale.text("meeting_exit_btn"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.exit_immersive(window, cx);
                    })),
            );

        h_flex()
            .id("meeting-header")
            .flex_none()
            .w_full()
            .h(px(52.))
            .px(px(16.))
            .items_center()
            .justify_between()
            .gap(px(12.))
            .bg(pal.paper_bg)
            .border_b_1()
            .border_color(pal.subtle_border)
            .test_support()
            .child(left)
            .when_some(narrow_tabs, |d, tabs| d.child(tabs))
            .child(right)
            .into_any_element()
    }

    fn render_meeting_transcript_pane(
        &self,
        m: &MeetingSession,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let filtered = m.filtered_indices();
        let has_audio = m.recorded_audio_path.as_ref().is_some_and(|p| p.is_file());
        let reduce = cx.reduce_motion();

        // 顶部检索与重点筛选条：对齐全站 32px 搜索框（同主页 `home_search_input`）与 32×32 纯图标星标筛选钮
        let filter_starred_active = m.filter_starred_only;
        let filter_bar = h_flex()
            .flex_none()
            .w_full()
            .h(px(52.))
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .bg(pal.home_canvas_bg)
            .border_b_1()
            .border_color(pal.subtle_border)
            .child(
                div().flex_1().min_w_0().child(
                    text_field::input(&self.meeting_search_input)
                        .text_size(px(13.))
                        .cleanable(true)
                        .prefix(
                            Icon::default()
                                .path("icons/search.svg")
                                .size(px(14.))
                                .flex_shrink_0()
                                .text_color(pal.text_dimmed),
                        ),
                ),
            )
            .child(
                h_flex()
                    .id("meeting-filter-starred")
                    .flex_none()
                    .size(px(32.))
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if filter_starred_active {
                        pal.accent.opacity(0.38)
                    } else {
                        pal.border
                    })
                    .bg(if filter_starred_active {
                        pal.accent.opacity(0.12)
                    } else {
                        pal.card_surface
                    })
                    .hover(move |s| s.border_color(pal.accent.opacity(0.55)))
                    .tooltip({
                        let tip = locale.text("meeting_filter_starred");
                        move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                        }
                    })
                    .test_support()
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(m) = &mut this.meeting {
                            m.filter_starred_only = !m.filter_starred_only;
                            cx.notify();
                        }
                    }))
                    .child(
                        Icon::default()
                            .path("icons/star.svg")
                            .size(px(15.))
                            .text_color(if filter_starred_active {
                                pal.accent
                            } else {
                                pal.text_muted
                            }),
                    ),
            );

        // 外放串音、声音太小的温和提醒条（用 `motion::reveal_vertical` 平滑展开/收起）
        type Dismiss = fn(&mut MeetingSession);
        let notices: [(&'static str, bool, &'static str, &'static str, &'static str, Dismiss); 2] = [
            (
                "meeting-echo-banner",
                m.speaker_leak_warned && !m.speaker_leak_dismissed,
                "icons/headphones.svg",
                locale.text("meeting_echo_warning"),
                "meeting-echo-dismiss",
                |m| m.speaker_leak_dismissed = true,
            ),
            (
                "meeting-quiet-banner",
                m.mic_too_quiet,
                "icons/mic.svg",
                locale.text("meeting_mic_too_quiet"),
                "meeting-quiet-dismiss",
                |m| m.mic_too_quiet = false,
            ),
        ];
        let notice_banners = notices.map(|(id, show, icon, text, dismiss_id, dismiss)| motion::reveal_vertical(
            id,
            show,
            h_flex()
                .w_full()
                .px(px(12.))
                .py(px(7.))
                .gap(px(8.))
                .items_center()
                .justify_between()
                .bg(pal.accent.opacity(0.08))
                .border_b_1()
                .border_color(pal.subtle_border)
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .min_w_0()
                        .child(
                            Icon::default()
                                .path(icon)
                                .size(px(14.))
                                .flex_none()
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(pal.text)
                                .child(text),
                        ),
                )
                .child(
                    Button::new(dismiss_id)
                        .ghost()
                        .xsmall()
                        .compact()
                        .rounded_full()
                        .icon(lucide_icon("icons/x.svg"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(m) = &mut this.meeting {
                                dismiss(m);
                                cx.notify();
                            }
                        })),
                ),
            window,
            cx,
        ));

        // 音源没打开：明确告诉用户哪一方的发言没有被记录
        let (local_failed, remote_failed) = m.failed_sources();
        let source_banner = motion::reveal_vertical(
            "meeting-source-banner",
            local_failed || remote_failed,
            v_flex()
                .w_full()
                .px(px(12.))
                .py(px(7.))
                .gap(px(4.))
                .bg(cx.theme().danger.opacity(0.08))
                .border_b_1()
                .border_color(pal.subtle_border)
                .children(
                    [
                        (local_failed, "icons/mic-off.svg", "meeting_mic_unavailable"),
                        (remote_failed, "icons/headphones.svg", "meeting_remote_unavailable"),
                    ]
                    .into_iter()
                    .filter(|(failed, ..)| *failed)
                    .map(|(_, icon, key)| {
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .child(
                                Icon::default()
                                    .path(icon)
                                    .size(px(14.))
                                    .flex_none()
                                    .text_color(cx.theme().danger),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(pal.text)
                                    .child(locale.text(key)),
                            )
                    }),
                ),
            window,
            cx,
        );

        let spinner_el = |reduce: bool, pal: Palette| -> AnyElement {
            if reduce {
                Icon::default()
                    .path("icons/loader.svg")
                    .size(px(14.))
                    .text_color(pal.accent)
                    .into_any_element()
            } else {
                Spinner::new().small().color(pal.accent).into_any_element()
            }
        };

        // 缺模型 / 下载中 / 错误内联引导卡片
        let state_banner: Option<AnyElement> = if let Some(dl) = &self.asr.download {
            Some(
                h_flex()
                    .m(px(12.))
                    .p(px(12.))
                    .rounded(px(11.))
                    .bg(pal.card_surface)
                    .border_1()
                    .border_color(pal.border)
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(spinner_el(reduce, pal))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(pal.text)
                                    .child(locale.format("asr_bar_downloading", "pct", &dl.pct.to_string())),
                            ),
                    )
                    .child(
                        Button::new("meeting-dl-cancel")
                            .ghost()
                            .small()
                            .rounded_full()
                            .label(locale.text("cancel"))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_asr_download(cx))),
                    )
                    .into_any_element(),
            )
        } else {
            match &m.phase {
                MeetingPhase::NeedsModel(lang) => {
                    let target_lang = *lang;
                    let total_mb = format!(
                        "{:.0}",
                        target_lang.model_id().approx_download_mib()
                            + models::AsrModelId::SileroVad.approx_download_mib()
                    );
                    Some(
                        v_flex()
                            .id("meeting-needs-model-card")
                            .m(px(14.))
                            .p(px(16.))
                            .gap(px(10.))
                            .rounded(px(11.))
                            .bg(pal.card_surface)
                            .border_1()
                            .border_color(pal.border)
                            .test_support()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(locale.format("asr_bar_need_model", "size", &total_mb)),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child({
                                        #[cfg(windows)]
                                        {
                                            Button::new("meeting-download-models")
                                                .primary()
                                                .h(px(32.))
                                                .px(px(14.))
                                                .rounded_full()
                                                .label(locale.text("asr_bar_download_btn"))
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.meeting_download_models(target_lang, window, cx);
                                                }))
                                                .into_any_element()
                                        }
                                        #[cfg(not(windows))]
                                        {
                                            div().into_any_element()
                                        }
                                    })
                                    .child(
                                        Button::new("meeting-open-voice-settings")
                                            .outline()
                                            .h(px(32.))
                                            .px(px(14.))
                                            .rounded_full()
                                            .label(locale.text("wb_go_download_font"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.meeting_open_voice_settings(window, cx);
                                            })),
                                    ),
                            )
                            .into_any_element(),
                    )
                }
                MeetingPhase::LoadingModel(lang) => Some(
                    h_flex()
                        .m(px(12.))
                        .p(px(12.))
                        .rounded(px(11.))
                        .bg(pal.card_surface)
                        .border_1()
                        .border_color(pal.border)
                        .items_center()
                        .gap(px(8.))
                        .child(spinner_el(reduce, pal))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(pal.text_muted)
                                .child(locale.format("asr_bar_loading", "lang", &lang.short_label())),
                        )
                        .into_any_element(),
                ),
                MeetingPhase::Error(msg) => Some(
                    h_flex()
                        .m(px(12.))
                        .p(px(12.))
                        .rounded(px(11.))
                        .bg(pal.card_surface)
                        .border_1()
                        .border_color(pal.border)
                        .items_center()
                        .gap(px(8.))
                        .child(
                            Icon::default()
                                .path("icons/mic-off.svg")
                                .size(px(15.))
                                .text_color(pal.text_muted),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5))
                                .text_color(pal.text)
                                .child(locale.format("asr_err_generic", "detail", msg)),
                        )
                        .into_any_element(),
                ),
                _ => None,
            }
        };

        // 逐字稿卡片列表
        let mut cards = v_flex().w_full().p(px(12.)).gap(px(8.));
        if filtered.is_empty() && m.live_local.is_none() && m.live_remote.is_none() {
            cards = cards.child(
                v_flex()
                    .w_full()
                    .py(px(36.))
                    .px(px(20.))
                    .items_center()
                    .gap(px(8.))
                    .child(
                        Icon::default()
                            .path("icons/audio-lines.svg")
                            .size(px(24.))
                            .text_color(pal.text_dimmed),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(pal.text_muted)
                            .child(locale.text("meeting_transcript_empty")),
                    ),
            );
        } else {
            for (pos, entry_ix) in filtered.iter().enumerate() {
                let entry = &m.entries[*entry_ix];
                let can_merge_up = m.can_merge_up(*entry_ix);
                cards = cards.child(self.render_transcript_card(
                    pos,
                    entry,
                    m,
                    can_merge_up,
                    has_audio,
                    pal,
                    locale,
                    cx,
                ));
            }
        }

        // 底部实时未定稿流式卡片（远端 / 本地，逐字吐字 + 柔和滑入动效）
        if let Some(live) = &m.live_remote {
            cards = cards.child(self.render_live_partial_card(
                "meeting-live-remote",
                m.live_remote_epoch,
                &m.default_speaker_for(MeetingTrack::RemoteLoopback),
                false,
                MeetingTrack::RemoteLoopback,
                live,
                reduce,
                pal,
            ));
        }
        if let Some(live) = &m.live_local {
            cards = cards.child(self.render_live_partial_card(
                "meeting-live-local",
                m.live_local_epoch,
                &m.default_speaker_for(MeetingTrack::LocalMic),
                !m.in_room(),
                MeetingTrack::LocalMic,
                live,
                reduce,
                pal,
            ));
        }

        // 滚动锁定时底部浮现「回到底部」胶囊（采用临界阻尼 `overlay_presence` 进退场，不瞬闪）
        let show_scroll_pill = m.scroll_locked && m.unseen_count > 0;
        let pill_presence =
            motion::overlay_presence("meeting-scroll-pill", show_scroll_pill, window, cx);
        let scroll_pill = pill_presence.visible().then(|| {
            let btn = Button::new("meeting-scroll-bottom")
                .primary()
                .h(px(32.))
                .px(px(14.))
                .rounded_full()
                .icon(lucide_icon("icons/arrow-down.svg"))
                .label(locale.format("meeting_new_entries_pill", "count", &m.unseen_count.max(1).to_string()))
                .when(pill_presence.open, |b| {
                    b.on_click(cx.listener(|this, _, _, cx| {
                        this.meeting_scroll_to_bottom(cx);
                    }))
                });
            div()
                .absolute()
                .bottom(px(12.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(pill_presence.apply(div().child(btn), motion::PopoverDirection::Up(8.0)))
        });

        let scroll_area = div()
            .relative()
            .flex_1()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .id("meeting-transcript-list")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&m.transcript_scroll)
                    .test_support()
                    .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                        let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
                        if dy > 1.0
                            && let Some(m) = &mut this.meeting
                            && !m.scroll_locked
                        {
                            m.scroll_locked = true;
                            cx.notify();
                        }
                    }))
                    .child(cards),
            )
            .vertical_scrollbar(&m.transcript_scroll)
            .when_some(scroll_pill, |d, pill| d.child(pill));

        // 遵循 `DESIGN.md`：右栏用羊皮纸灰 `home_canvas_bg`（浅色 #f6f7f9 / 深色 #191a1c），与左栏纯白纸面形成清晰分区
        v_flex()
            .id("meeting-transcript-pane")
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(pal.home_canvas_bg)
            .test_support()
            .child(filter_bar)
            .child(source_banner)
            .children(notice_banners)
            .when_some(state_banner, |d, b| d.child(b))
            .child(scroll_area)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_transcript_card(
        &self,
        pos: usize,
        entry: &TranscriptEntry,
        m: &MeetingSession,
        can_merge_up: bool,
        has_audio: bool,
        pal: Palette,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let entry_id = entry.id;
        let is_editing = m.editing_entry_id == Some(entry_id);
        let is_renaming = m.renaming_entry_id == Some(entry_id);
        let is_playing = m.playing_entry_id == Some(entry_id);
        let is_me = entry.track == MeetingTrack::LocalMic && !m.in_room();
        let ts = format_timestamp(entry.start_secs);

        // 时间戳胶囊：有保存录音时可点击跳转播放
        let ts_chip = h_flex()
            .id(("meeting-ts", pos))
            .px(px(6.))
            .py(px(2.))
            .rounded(px(5.))
            .gap(px(4.))
            .items_center()
            .bg(if is_playing {
                pal.accent.opacity(0.16)
            } else {
                pal.muted_surface
            })
            .text_size(px(11.))
            .font(theme::mono_font())
            .text_color(if is_playing { pal.accent } else { pal.text_dimmed })
            .when(has_audio, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(pal.accent.opacity(0.14)).text_color(pal.accent))
                    .child(
                        Icon::default()
                            .path(if is_playing {
                                "icons/square.svg"
                            } else {
                                "icons/play.svg"
                            })
                            .size(px(10.))
                            .text_color(if is_playing { pal.accent } else { pal.text_muted }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.meeting_play_timestamp(entry_id, window, cx);
                    }))
            })
            .child(ts);

        // 说话人徽章（或内联改名框）
        let speaker_el: AnyElement = if is_renaming {
            h_flex()
                .items_center()
                .gap(px(4.))
                .child(
                    div().w(px(120.)).child(
                        text_field::input(&self.meeting_rename_input)
                            .small(),
                    ),
                )
                .child(
                    Button::new(("meeting-rename-one", pos))
                        .outline()
                        .h(px(28.))
                        .px(px(10.))
                        .rounded_full()
                        .label(locale.text("meeting_rename_one"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.meeting_commit_rename_speaker(false, window, cx);
                        })),
                )
                .child(
                    Button::new(("meeting-rename-all", pos))
                        .primary()
                        .h(px(28.))
                        .px(px(10.))
                        .rounded_full()
                        .label(locale.text("meeting_rename_all"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.meeting_commit_rename_speaker(true, window, cx);
                        })),
                )
                .child(
                    Button::new(("meeting-rename-cancel", pos))
                        .ghost()
                        .w(px(28.))
                        .h(px(28.))
                        .p_0()
                        .rounded_full()
                        .icon(lucide_icon("icons/x.svg"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.meeting_cancel_rename_speaker(window, cx);
                        })),
                )
                .into_any_element()
        } else {
            h_flex()
                .id(("meeting-speaker", pos))
                .px(px(7.))
                .py(px(2.))
                .rounded(px(5.))
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .bg(if is_me {
                    pal.accent.opacity(0.12)
                } else {
                    pal.muted_surface
                })
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_me { pal.accent } else { pal.text })
                .hover(move |s| s.bg(pal.hover_bg))
                .test_support()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.meeting_begin_rename_speaker(entry_id, window, cx);
                }))
                .child(entry.speaker.clone())
                .into_any_element()
        };

        // 卡片右上角轻量操作组（26×26 清晰圆钮；星标激活态采用柔和蓝底圆徽章，不抢主 CTA 焦点）
        let starred = entry.starred;
        let actions = h_flex()
            .items_center()
            .gap(px(2.))
            .child(
                Button::new(("meeting-quote", pos))
                    .ghost()
                    .w(px(26.))
                    .h(px(26.))
                    .p_0()
                    .rounded_full()
                    .icon(lucide_icon("icons/quote.svg"))
                    .tooltip(locale.text("meeting_action_quote"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.meeting_quote_to_notes(entry_id, window, cx);
                    })),
            )
            .child(
                h_flex()
                    .id(("meeting-star", pos))
                    .size(px(26.))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(if starred {
                        pal.accent.opacity(0.14)
                    } else {
                        transparent_black()
                    })
                    .hover(move |s| {
                        s.bg(if starred {
                            pal.accent.opacity(0.20)
                        } else {
                            pal.hover_bg
                        })
                    })
                    .tooltip({
                        let tip = locale.text("meeting_action_star");
                        move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx)
                        }
                    })
                    .test_support()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.meeting_toggle_star(entry_id, cx);
                    }))
                    .child(
                        Icon::default()
                            .path("icons/star.svg")
                            .size(px(14.))
                            .text_color(if starred { pal.accent } else { pal.text_muted }),
                    ),
            )
            .when(can_merge_up, |row| {
                row.child(
                    Button::new(("meeting-merge", pos))
                        .ghost()
                        .w(px(26.))
                        .h(px(26.))
                        .p_0()
                        .rounded_full()
                        .icon(lucide_icon("icons/merge.svg"))
                        .tooltip(locale.text("meeting_action_merge"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.meeting_merge_entry_up(entry_id, cx);
                        })),
                )
            })
            .child(
                Button::new(("meeting-split", pos))
                    .ghost()
                    .w(px(26.))
                    .h(px(26.))
                    .p_0()
                    .rounded_full()
                    .icon(lucide_icon("icons/scissors.svg"))
                    .tooltip(locale.text("meeting_action_split"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.meeting_split_entry(entry_id, cx);
                    })),
            );

        // 正文（或点击原地编辑输入框；新定稿若仍有未吐完的尾字，继续平滑逐字呈现）
        let body: AnyElement = if is_editing {
            v_flex()
                .w_full()
                .gap(px(8.))
                .child(text_field::input(&self.meeting_edit_input).text_size(px(13.)))
                .child(
                    h_flex()
                        .items_center()
                        .justify_end()
                        .gap(px(6.))
                        .child(
                            Button::new(("meeting-edit-cancel", pos))
                                .ghost()
                                .h(px(28.))
                                .px(px(10.))
                                .rounded_full()
                                .label(locale.text("cancel"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.meeting_cancel_edit_entry(window, cx);
                                })),
                        )
                        .child(
                            Button::new(("meeting-edit-save", pos))
                                .primary()
                                .h(px(28.))
                                .px(px(12.))
                                .rounded_full()
                                .icon(lucide_icon("icons/check.svg"))
                                .label(locale.text("meeting_save_edit"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.meeting_commit_edit_entry(window, cx);
                                })),
                        ),
                )
                .into_any_element()
        } else {
            let text_el = if entry.reveal.needs_tick() {
                render_streaming_text(
                    &entry.reveal,
                    None,
                    entry.reveal.is_streaming(),
                    pal.text,
                    pal.text,
                    pal.accent,
                )
            } else {
                div().w_full().child(entry.text.clone()).into_any_element()
            };
            div()
                .id(("meeting-entry-text", pos))
                .w_full()
                .text_size(px(13.5))
                .line_height(px(21.5))
                .text_color(pal.text)
                .cursor_text()
                .test_support()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.meeting_begin_edit_entry(entry_id, window, cx);
                }))
                .child(text_el)
                .into_any_element()
        };

        let card = v_flex()
            .id(("meeting-entry", pos))
            .w_full()
            .p(px(12.))
            .gap(px(6.))
            .rounded(px(11.))
            .bg(pal.card_surface)
            .border_1()
            .border_color(if is_editing {
                pal.accent.opacity(0.55)
            } else if entry.starred {
                pal.accent.opacity(0.30)
            } else {
                pal.border
            })
            .test_support()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .child(ts_chip)
                            .child(speaker_el),
                    )
                    .child(actions),
            )
            .child(body);

        if entry.animate_enter && !cx.reduce_motion() {
            motion::animate_popover_dir(
                card,
                ("meeting-entry-enter", entry_id),
                motion::PopoverDirection::Up(10.0),
            )
            .into_any_element()
        } else {
            card.into_any_element()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_live_partial_card(
        &self,
        id: &'static str,
        epoch: u64,
        speaker: &str,
        is_me: bool,
        track: MeetingTrack,
        live: &LivePartial,
        reduce: bool,
        pal: Palette,
    ) -> AnyElement {
        let (dot_id, wave_id) = match track {
            MeetingTrack::LocalMic => ("meeting-live-local-dot", "meeting-live-local-wave"),
            MeetingTrack::RemoteLoopback => ("meeting-live-remote-dot", "meeting-live-remote-wave"),
        };
        let card = v_flex()
            .id(id)
            .w_full()
            .p(px(12.))
            .gap(px(6.))
            .rounded(px(11.))
            .bg(pal.card_surface)
            .border_1()
            .border_color(pal.accent.opacity(0.38))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(render_live_dot(dot_id, true, false, reduce, pal))
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .bg(pal.muted_surface)
                                    .text_size(px(11.))
                                    .font(theme::mono_font())
                                    .text_color(pal.text_dimmed)
                                    .child(format_timestamp(live.offset_secs)),
                            )
                            .child(
                                div()
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .bg(if is_me {
                                        pal.accent.opacity(0.12)
                                    } else {
                                        pal.muted_surface
                                    })
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if is_me { pal.accent } else { pal.text })
                                    .child(speaker.to_string()),
                            ),
                    )
                    .child(render_mini_stream_wave(wave_id, reduce, pal)),
            )
            .child(
                div()
                    .w_full()
                    .text_size(px(13.5))
                    .line_height(px(21.5))
                    .text_color(pal.text)
                    .child(render_streaming_text(
                        &live.reveal,
                        Some(live.open.len()),
                        true,
                        pal.text,
                        pal.text_muted,
                        pal.accent,
                    )),
            );

        if reduce {
            card.into_any_element()
        } else {
            motion::animate_popover_dir(card, (id, epoch), motion::PopoverDirection::Up(8.0))
                .into_any_element()
        }
    }

    fn render_meeting_control_bar(
        &self,
        m: &MeetingSession,
        pal: Palette,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let recording = m.phase.is_recording();
        let paused = m.phase.is_paused();
        let reduce = cx.reduce_motion();
        let local_muted = m.local_muted;
        let remote_muted = m.remote_muted;
        let (local_failed, remote_failed) = m.failed_sources();
        let danger = cx.theme().danger;
        let local_active = recording && !paused && !local_muted && !local_failed;
        let remote_active = recording
            && !paused
            && !remote_muted
            && !remote_failed;

        let local_tip = if local_failed {
            locale.text("meeting_mic_unavailable")
        } else if local_muted {
            locale.text("meeting_unmute_mic")
        } else {
            locale.text("meeting_mute_mic")
        };
        let remote_tip = if remote_failed {
            locale.text("meeting_remote_unavailable")
        } else if remote_muted {
            locale.text("meeting_unmute_remote")
        } else {
            locale.text("meeting_mute_remote")
        };

        let meters = h_flex()
            .items_center()
            .gap(px(10.))
            .child(
                h_flex()
                    .id("meeting-mute-local")
                    .h(px(32.))
                    .px(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(if local_muted {
                        pal.muted_surface
                    } else {
                        transparent_black()
                    })
                    .hover(move |s| s.bg(pal.hover_bg))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(local_tip).build(window, cx)
                    })
                    .test_support()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.meeting_toggle_track_mute(MeetingTrack::LocalMic, cx);
                    }))
                    .child(
                        Icon::default()
                            .path(if local_muted || local_failed {
                                "icons/mic-off.svg"
                            } else {
                                "icons/mic.svg"
                            })
                            .size(px(15.))
                            .text_color(if local_failed {
                                danger
                            } else if local_muted {
                                pal.text_dimmed
                            } else if local_active && m.local_meter.is_speaking() {
                                pal.accent
                            } else {
                                pal.text_muted
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if local_failed {
                                danger
                            } else if local_muted {
                                pal.text_dimmed
                            } else if local_active && m.local_meter.is_speaking() {
                                pal.text
                            } else {
                                pal.text_muted
                            })
                            .child(locale.text(if m.in_room() { "meeting_speaker_room" } else { "meeting_speaker_me" })),
                    )
                    .child(render_audio_meter(
                        "meeting-eq-local",
                        &m.local_meter,
                        local_active,
                        reduce,
                        pal,
                    )),
            )
            .children((!m.in_room()).then(||
                h_flex()
                    .id("meeting-mute-remote")
                    .h(px(32.))
                    .px(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .rounded_full()
                    .cursor_pointer()
                    .bg(if remote_muted {
                        pal.muted_surface
                    } else {
                        transparent_black()
                    })
                    .hover(move |s| s.bg(pal.hover_bg))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(remote_tip).build(window, cx)
                    })
                    .test_support()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.meeting_toggle_track_mute(MeetingTrack::RemoteLoopback, cx);
                    }))
                    .child(
                        Icon::default()
                            .path(if remote_muted || remote_failed {
                                "icons/volume-x.svg"
                            } else {
                                "icons/volume-2.svg"
                            })
                            .size(px(15.))
                            .text_color(if remote_failed {
                                danger
                            } else if remote_muted {
                                pal.text_dimmed
                            } else if remote_active && m.remote_meter.is_speaking() {
                                pal.accent
                            } else {
                                pal.text_muted
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if remote_failed {
                                danger
                            } else if remote_muted {
                                pal.text_dimmed
                            } else if remote_active && m.remote_meter.is_speaking() {
                                pal.text
                            } else {
                                pal.text_muted
                            })
                            .child(locale.text("meeting_track_remote")),
                    )
                    .child(render_audio_meter(
                        "meeting-eq-remote",
                        &m.remote_meter,
                        remote_active,
                        reduce,
                        pal,
                    )),
            ));

        // 音频源切换下拉胶囊：短标签克制展示，完整设备/进程名置于 Tooltip 与下拉菜单
        let src_key = menu_key("meeting-source-menu", 0);
        let (src_short, src_full) = match &m.remote_target {
            RemoteAudioTarget::Auto => {
                if let MeetingPhase::Recording { remote_label, .. } = &m.phase
                    && !remote_label.is_empty()
                {
                    (compact_process_label(remote_label), remote_label.clone())
                } else {
                    (
                        locale.text("meeting_source_auto_short").to_string(),
                        locale.text("meeting_source_auto").to_string(),
                    )
                }
            }
            RemoteAudioTarget::Process { label, .. } => {
                (compact_process_label(label), label.clone())
            }
            RemoteAudioTarget::SystemConsole => (
                locale.text("meeting_source_system_short").to_string(),
                locale.text("meeting_source_system").to_string(),
            ),
            RemoteAudioTarget::SystemCommunications => (
                locale.text("meeting_source_comms_short").to_string(),
                locale.text("meeting_source_comms").to_string(),
            ),
            RemoteAudioTarget::MicOnly => (
                locale.text("meeting_source_room_short").to_string(),
                locale.text("meeting_source_room").to_string(),
            ),
        };
        let source_dropdown = self.menu_trigger(
            src_key,
            Button::new("meeting-source-dropdown")
                .outline()
                .h(px(32.))
                .px(px(11.))
                .rounded_full()
                .icon(lucide_icon(if m.in_room() { "icons/users.svg" } else { "icons/headphones.svg" }))
                .label(src_short)
                .tooltip(src_full)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let loc = Self::locale(cx);
                    let cur = this
                        .meeting
                        .as_ref()
                        .map(|m| m.remote_target.clone())
                        .unwrap_or_default();
                    let mut entries = vec![
                        MenuEntry::item(loc.text("meeting_source_auto"), |this, window, cx| {
                            this.meeting_set_remote_target(RemoteAudioTarget::Auto, window, cx);
                        })
                        .checked(cur == RemoteAudioTarget::Auto),
                        MenuEntry::item(loc.text("meeting_source_room"), |this, window, cx| {
                            this.meeting_set_remote_target(RemoteAudioTarget::MicOnly, window, cx);
                        })
                        .checked(cur == RemoteAudioTarget::MicOnly),
                    ];
                    #[cfg(windows)]
                    if crate::platform::audio::supports_process_loopback()
                        && let Some(m) = &this.meeting
                        && !m.detected_apps.is_empty()
                    {
                        entries.push(MenuEntry::separator());
                        for app in &m.detected_apps {
                            let pid = app.pid;
                            let label = app.display_name.to_string();
                            let target = RemoteAudioTarget::Process {
                                pid,
                                label: label.clone(),
                            };
                            let checked = cur == target;
                            entries.push(
                                MenuEntry::item(
                                    format!("{label} ({})", app.exe_name),
                                    move |this, window, cx| {
                                        this.meeting_set_remote_target(
                                            RemoteAudioTarget::Process {
                                                pid,
                                                label: label.clone(),
                                            },
                                            window,
                                            cx,
                                        );
                                    },
                                )
                                .checked(checked),
                            );
                        }
                    }
                    entries.push(MenuEntry::separator());
                    entries.push(
                        MenuEntry::item(loc.text("meeting_source_system"), |this, window, cx| {
                            this.meeting_set_remote_target(
                                RemoteAudioTarget::SystemConsole,
                                window,
                                cx,
                            );
                        })
                        .checked(cur == RemoteAudioTarget::SystemConsole),
                    );
                    entries.push(
                        MenuEntry::item(loc.text("meeting_source_comms"), |this, window, cx| {
                            this.meeting_set_remote_target(
                                RemoteAudioTarget::SystemCommunications,
                                window,
                                cx,
                            );
                        })
                        .checked(cur == RemoteAudioTarget::SystemCommunications),
                    );
                    #[cfg(windows)]
                    {
                        entries.push(MenuEntry::separator());
                        entries.push(MenuEntry::item(
                            loc.text("meeting_refresh_apps"),
                            |this, _, cx| this.meeting_refresh_detected_apps(cx),
                        ));
                    }
                    this.toggle_trigger_menu(src_key, Anchor::BottomLeft, entries, cx);
                })),
        );

        // 语种切换胶囊（极简「中文 / EN」，完整名称见 Tooltip 与菜单）
        let lang_key = menu_key("meeting-lang-menu", 0);
        let cur_lang = self.prefs.asr_language;
        let lang_btn = self.menu_trigger(
            lang_key,
            Button::new("meeting-lang-pill")
                .ghost()
                .h(px(32.))
                .px(px(10.))
                .rounded_full()
                .label(cur_lang.compact_label())
                .tooltip(cur_lang.short_label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let cur = this.prefs.asr_language;
                    let entries = AsrLanguage::ALL
                        .into_iter()
                        .map(|choice| {
                            MenuEntry::item(choice.short_label(), move |this, window, cx| {
                                this.meeting_set_language(choice, window, cx);
                            })
                            .checked(cur == choice)
                        })
                        .collect();
                    this.toggle_trigger_menu(lang_key, Anchor::BottomLeft, entries, cx);
                })),
        );

        // 录音控制：对齐 `dictation_bar.rs` 与成熟会议工具，右下角暂停/停止/开始采用 32×32 纯图标圆钮 + Tooltip
        let transport = if recording {
            h_flex()
                .items_center()
                .gap(px(8.))
                .child(
                    Button::new("meeting-pause-btn")
                        .outline()
                        .w(px(32.))
                        .h(px(32.))
                        .p_0()
                        .rounded_full()
                        .icon(lucide_icon(if paused {
                            "icons/play.svg"
                        } else {
                            "icons/pause.svg"
                        }))
                        .tooltip(if paused {
                            locale.text("asr_bar_resume")
                        } else {
                            locale.text("asr_bar_pause")
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.meeting_toggle_pause(cx))),
                )
                .child(
                    Button::new("meeting-stop-btn")
                        .primary()
                        .w(px(32.))
                        .h(px(32.))
                        .p_0()
                        .rounded_full()
                        .icon(lucide_icon("icons/square.svg"))
                        .tooltip(locale.text("meeting_stop_recording"))
                        .on_click(cx.listener(|this, _, _, cx| this.meeting_stop_recording(cx))),
                )
        } else {
            h_flex().items_center().gap(px(8.)).child(
                Button::new("meeting-record-btn")
                    .primary()
                    .w(px(32.))
                    .h(px(32.))
                    .p_0()
                    .rounded_full()
                    .icon(lucide_icon("icons/mic.svg"))
                    .tooltip(locale.text("meeting_start_recording"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.meeting_start_recording(window, cx);
                    })),
            )
        };

        h_flex()
            .id("meeting-control-bar")
            .flex_none()
            .w_full()
            .h(px(56.))
            .px(px(16.))
            .items_center()
            .justify_between()
            .gap(px(12.))
            .bg(pal.paper_bg)
            .border_t_1()
            .border_color(pal.subtle_border)
            .test_support()
            .child(meters)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .child(source_dropdown)
                    .child(lang_btn)
                    .child(transport),
            )
            .into_any_element()
    }
}
