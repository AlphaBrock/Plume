//! 编辑区底部居中的实时语音听写浮动胶囊（视觉语言对齐 `agent_review_bar.rs` 与 `DESIGN.md`）：
//! - 听写中：克制录音指示点、4 格实时麦克风电平、语种切换胶囊、暂停/继续、停止；
//! - 缺少模型：原地一键下载（~37 MiB，带实时百分比与取消）或跳转语音设置；
//! - 权限被拒：一键打开 Windows 系统「隐私与安全性 → 麦克风」。

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable, h_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Styled, TestSupportExt, Window, div, px,
};

use crate::asr::models::AsrLanguage;
use crate::asr::service::DictationError;
use crate::ui::motion;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::agent_review_bar;
use crate::workspace::chrome::menu::{MenuEntry, menu_key};
use crate::workspace::substates::asr::{
    AsrDownloadTarget, DictationBarSnapshot, DictationPhase,
};
use crate::workspace::types::{EditorViewMode, lucide_icon};

const BAR_BOTTOM_BASE: f32 = 40.0;
const BAR_H: f32 = 38.0;

impl MarkdownWorkspace {
    /// 渲染编辑区底部语音听写浮动胶囊；若 AI 审阅条也可见，自动上移 44 px 避让不重叠。
    pub(in crate::workspace) fn render_dictation_bar(
        &mut self,
        pal: Palette,
        left_offset: f32,
        right_offset: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.show_home
            || self.presenting()
            || self.in_meeting_mode()
            || self.whiteboard_editor.is_some()
            || self.image_viewer.is_some()
        {
            self.asr.bar_last = None;
            return None;
        }
        let open = self.asr.bar_should_show();
        let presence = motion::overlay_presence("dictation-bar", open, window, cx);
        if open {
            self.asr.bar_last = Some(DictationBarSnapshot {
                phase: self.asr.phase.clone(),
                downloading_pct: self
                    .asr
                    .download
                    .as_ref()
                    .filter(|d| d.auto_start_lang.is_some())
                    .map(|d| d.pct),
            });
        }
        if !presence.visible() {
            return None;
        }
        let snap = self.asr.bar_last.clone()?;
        let bar = self.render_dictation_bar_shell(&snap, presence.open, pal, cx);
        let bar = presence.apply(
            div().max_w_full().min_w_0().flex().child(bar),
            motion::PopoverDirection::Up(10.0),
        );
        // 与 AI 审阅条同时显示时向上错开一层，互不遮挡
        let bottom = if self.agent.bar_shown {
            BAR_BOTTOM_BASE + 44.0
        } else {
            BAR_BOTTOM_BASE
        };
        let _ = agent_review_bar::BAR_CLEARANCE;
        Some(
            h_flex()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(bottom))
                .px(px(crate::ui::theme::GAP))
                .when(left_offset > 0.5, |d| d.child(div().flex_none().w(px(left_offset))))
                .child(div().flex_1().min_w_0().px(px(12.)).flex().justify_center().child(bar))
                .when(right_offset > 0.5, |d| d.child(div().flex_none().w(px(right_offset))))
                .into_any_element(),
        )
    }

    fn render_dictation_bar_shell(
        &self,
        snap: &DictationBarSnapshot,
        live: bool,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let locale = Self::locale(cx);
        let listening = matches!(snap.phase, DictationPhase::Listening { paused: false, .. });
        let shell = h_flex()
            .id("dictation-bar")
            .h(px(BAR_H))
            .max_w(px(640.))
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap(px(6.))
            .px(px(10.))
            .rounded_full()
            .bg(pal.card_surface)
            .border_1()
            .border_color(if listening {
                pal.accent.opacity(0.55)
            } else {
                pal.border
            })
            .text_size(px(13.))
            .text_color(pal.text)
            .test_support()
            .when(live, |d| {
                d.occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            });

        let reduce = cx.reduce_motion();
        let spinner_icon = || -> AnyElement {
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

        // 1. 正在行内下载模型
        if let Some(pct) = snap.downloading_pct {
            return shell
                .child(spinner_icon())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(pal.text)
                        .child(locale.format("asr_bar_downloading", "pct", &pct.to_string())),
                )
                .child(
                    Button::new("dictation-dl-cancel")
                        .ghost()
                        .small()
                        .rounded_full()
                        .label(locale.text("cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_asr_download(cx))),
                )
                .into_any_element();
        }

        match &snap.phase {
            DictationPhase::LoadingModel(lang) => shell
                .child(spinner_icon())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(pal.text_muted)
                        .child(locale.format("asr_bar_loading", "lang", &lang.short_label())),
                )
                .child(
                    Button::new("dictation-cancel-load")
                        .ghost()
                        .small()
                        .compact()
                        .rounded_full()
                        .icon(lucide_icon("icons/x.svg"))
                        .tooltip(locale.text("cancel"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dismiss_dictation_bar(window, cx);
                        })),
                )
                .into_any_element(),

            DictationPhase::NeedsModel(lang) => {
                let target_lang = *lang;
                let total_mb = format!(
                    "{:.0}",
                    target_lang.model_id().approx_download_mib()
                        + crate::asr::models::AsrModelId::SileroVad.approx_download_mib()
                );
                shell
                    .child(
                        Icon::default()
                            .path("icons/mic.svg")
                            .size(px(15.))
                            .flex_none()
                            .text_color(pal.accent),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(pal.text)
                            .child(locale.format("asr_bar_need_model", "size", &total_mb)),
                    )
                    .child({
                        #[cfg(windows)]
                        {
                            Button::new("dictation-download-now")
                                .primary()
                                .small()
                                .rounded_full()
                                .label(locale.text("asr_bar_download_btn"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_download_asr_models(
                                        AsrDownloadTarget::Language(target_lang),
                                        Some(target_lang),
                                        window,
                                        cx,
                                    );
                                }))
                                .into_any_element()
                        }
                        #[cfg(not(windows))]
                        {
                            div().into_any_element()
                        }
                    })
                    .child(
                        Button::new("dictation-open-settings")
                            .ghost()
                            .small()
                            .rounded_full()
                            .label(locale.text("wb_go_download_font"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_voice_settings_from_editor(window, cx);
                            })),
                    )
                    .child(
                        Button::new("dictation-close")
                            .ghost()
                            .small()
                            .compact()
                            .rounded_full()
                            .icon(lucide_icon("icons/x.svg"))
                            .tooltip(locale.text("global_search_close"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_dictation_bar(window, cx);
                            })),
                    )
                    .into_any_element()
            }

            DictationPhase::Listening {
                lang,
                paused,
                level,
                preview_open,
                preview_tail,
            } => {
                let lang_val = *lang;
                let lang_menu_key = menu_key("dictation-lang-menu", 0);
                let lang_pill = self.menu_trigger(
                    lang_menu_key,
                    Button::new("dictation-lang-pill")
                        .ghost()
                        .small()
                        .rounded_full()
                        .label(lang_val.short_label())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let cur = this.prefs.asr_language;
                            let entries = AsrLanguage::ALL
                                .into_iter()
                                .map(|choice| {
                                    MenuEntry::item(choice.short_label(), move |this, window, cx| {
                                        this.set_asr_language(choice, true, window, cx);
                                    })
                                    .checked(cur == choice)
                                })
                                .collect();
                            this.toggle_trigger_menu(lang_menu_key, Anchor::BottomLeft, entries, cx);
                        })),
                );

                // 4 格实时电平指示条（遵循单一强调色，暂停时置灰）
                let norm = (*level * 5.5).clamp(0.0, 1.0);
                let meter = h_flex()
                    .items_center()
                    .gap(px(2.))
                    .h(px(16.))
                    .children([0.35f32, 0.75, 1.0, 0.55].into_iter().map(|weight| {
                        let h = if *paused {
                            4.0
                        } else {
                            (4.0 + norm * 12.0 * weight).clamp(4.0, 16.0)
                        };
                        div()
                            .w(px(2.5))
                            .h(px(h))
                            .rounded_full()
                            .bg(if *paused {
                                pal.text_dimmed.opacity(0.45)
                            } else {
                                pal.accent
                            })
                    }));

                // 源码模式显示当前实时未定稿文本预览；WYSIWYG 模式已直接上屏，此处显示紧凑状态文字
                let status_text = if *paused {
                    locale.text("asr_bar_paused").to_string()
                } else if self.mode == EditorViewMode::SourceCode
                    && (!preview_open.is_empty() || !preview_tail.is_empty())
                {
                    crate::workspace::ops::asr_ops::combine_partial_text(preview_open, preview_tail)
                } else {
                    locale.text("asr_bar_listening").to_string()
                };

                shell
                    .child(
                        div()
                            .size(px(8.))
                            .flex_none()
                            .rounded_full()
                            .bg(if *paused {
                                pal.text_dimmed
                            } else {
                                pal.accent
                            }),
                    )
                    .child(meter)
                    .child(
                        div()
                            .min_w_0()
                            .max_w(px(240.))
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if *paused { pal.text_muted } else { pal.text })
                            .child(status_text),
                    )
                    .child(lang_pill)
                    .child(
                        Button::new("dictation-pause")
                            .ghost()
                            .small()
                            .compact()
                            .rounded_full()
                            .icon(lucide_icon(if *paused {
                                "icons/play.svg"
                            } else {
                                "icons/pause.svg"
                            }))
                            .tooltip(if *paused {
                                locale.text("asr_bar_resume")
                            } else {
                                locale.text("asr_bar_pause")
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_dictation_pause(cx);
                            })),
                    )
                    .child(
                        Button::new("dictation-stop")
                            .primary()
                            .small()
                            .compact()
                            .rounded_full()
                            .icon(lucide_icon("icons/square.svg"))
                            .tooltip(locale.text("asr_bar_stop"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.stop_dictation(window, cx);
                            })),
                    )
                    .into_any_element()
            }

            DictationPhase::Error(err) => {
                let (msg, show_privacy_btn) = match err {
                    DictationError::PermissionDenied => {
                        (locale.text("asr_err_permission").to_string(), true)
                    }
                    DictationError::NoMicrophone => {
                        (locale.text("asr_err_no_mic").to_string(), false)
                    }
                    DictationError::ModelMissing(_) => {
                        (locale.text("asr_err_model_missing").to_string(), false)
                    }
                    DictationError::Other(detail) => (
                        locale.format("asr_err_generic", "detail", detail),
                        false,
                    ),
                };
                shell
                    .child(
                        Icon::default()
                            .path("icons/mic-off.svg")
                            .size(px(15.))
                            .flex_none()
                            .text_color(pal.text_muted),
                    )
                    .child(div().min_w_0().truncate().text_color(pal.text).child(msg))
                    .when(show_privacy_btn, |d| {
                        #[cfg(windows)]
                        {
                            d.child(
                                Button::new("dictation-open-mic-privacy")
                                    .primary()
                                    .small()
                                    .rounded_full()
                                    .label(locale.text("asr_open_mic_privacy"))
                                    .on_click(cx.listener(|_, _, _, _| {
                                        crate::platform::audio::open_microphone_privacy_settings();
                                    })),
                            )
                        }
                        #[cfg(not(windows))]
                        {
                            d
                        }
                    })
                    .child(
                        Button::new("dictation-err-close")
                            .ghost()
                            .small()
                            .compact()
                            .rounded_full()
                            .icon(lucide_icon("icons/x.svg"))
                            .tooltip(locale.text("global_search_close"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.dismiss_dictation_bar(window, cx);
                            })),
                    )
                    .into_any_element()
            }

            DictationPhase::Idle => shell.into_any_element(),
        }
    }
}
