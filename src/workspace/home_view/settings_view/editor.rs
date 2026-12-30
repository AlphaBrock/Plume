//! 设置页「编辑器」分组：显示、编辑行为、源码格式、写作模式，以及白板的手写字体。

use gpui_kit::BoxShadow;

use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, Icon, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;
use gpui_kit::prelude::*;

use crate::markdown::style as plugins_md;
use crate::{platform, storage};
use crate::ui::i18n::Locale;
use crate::ui::theme::{self, Palette};
use crate::workspace::chrome::menu::{MenuEntry, menu_key};
use crate::workspace::chrome::more_menu::page_width_label;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{action_button, lucide_icon};

use super::{settings_dropdown_trigger, settings_group, settings_row};

/// 缩进示例，和存盘时的写法一致：对齐时子列表顶到上级「- 」之后，续行总是跟着自己那项的文字
fn indent_preview(width: usize, align: bool) -> String {
    let sub = if align { 2 } else { width };
    format!("- List item\n{:sub$}1. sub-item\n{:next$}line2", "", "", next = sub + 3)
}

/// 步进控件上按了什么：减或加几档，或者恢复默认
#[derive(Clone, Copy)]
enum Step {
    By(f32),
    Reset,
}

struct StepperIds {
    reset: &'static str,
    dec: &'static str,
    inc: &'static str,
}

/// 「− 数值 +」步进控件，不是默认值时左边多一个「重置」（字号、行高、字重共用）
fn text_size_stepper(
    ids: StepperIds,
    value: String,
    is_default: bool,
    pal: Palette,
    locale: Locale,
    cx: &mut Context<MarkdownWorkspace>,
    apply: fn(&mut MarkdownWorkspace, Step, &mut Context<MarkdownWorkspace>),
) -> AnyElement {
    let step_button = |id: &'static str, icon: &'static str, step: Step, cx: &mut Context<MarkdownWorkspace>| {
        Button::new(id)
            .ghost()
            .compact()
            .size(px(28.))
            .icon(lucide_icon(icon))
            .on_click(cx.listener(move |this, _, _, cx| apply(this, step, cx)))
    };
    h_flex()
        .items_center()
        .gap(px(8.))
        .when(!is_default, |d| {
            d.child(
                action_button(ids.reset)
                    .ghost()
                    .px(px(12.))
                    .label(locale.text("settings_font_reset"))
                    .on_click(cx.listener(move |this, _, _, cx| apply(this, Step::Reset, cx))),
            )
        })
        .child(
            h_flex()
                .items_center()
                .h(px(34.))
                .gap(px(2.))
                .px(px(3.))
                .rounded(px(8.))
                .bg(pal.muted_surface)
                .child(step_button(ids.dec, "icons/minus.svg", Step::By(-1.0), cx))
                .child(
                    div()
                        .min_w(px(56.))
                        .text_center()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(pal.text)
                        .child(value),
                )
                .child(step_button(ids.inc, "icons/plus.svg", Step::By(1.0), cx)),
        )
        .into_any_element()
}

impl MarkdownWorkspace {
    pub(super) fn render_settings_editor(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let font_size = self.base_font_size();
        let font_control = text_size_stepper(
            StepperIds { reset: "set-font-reset", dec: "set-font-dec", inc: "set-font-inc" },
            format!("{font_size:.1} px"),
            (font_size - plugins_md::BODY_FONT_SIZE).abs() < 0.05,
            pal,
            locale,
            cx,
            |this, step, cx| {
                this.prefs.font_size = match step {
                    Step::Reset => plugins_md::BODY_FONT_SIZE,
                    Step::By(n) => (this.base_font_size() + 0.5 * n).clamp(11.0, 28.0),
                };
                storage::save_prefs(&this.prefs);
                cx.notify();
            },
        );

        let line_height = self.body_line_height();
        let line_height_control = text_size_stepper(
            StepperIds { reset: "set-line-height-reset", dec: "set-line-height-dec", inc: "set-line-height-inc" },
            format!("{line_height:.1}"),
            line_height == plugins_md::BODY_LINE_HEIGHT,
            pal,
            locale,
            cx,
            |this, step, cx| {
                let next = match step {
                    Step::Reset => plugins_md::BODY_LINE_HEIGHT,
                    Step::By(n) => this.body_line_height() + plugins_md::BODY_LINE_HEIGHT_STEP * n,
                };
                this.set_body_line_height(next, cx);
            },
        );

        let font_weight = self.body_font_weight();
        let weight_control = text_size_stepper(
            StepperIds { reset: "set-font-weight-reset", dec: "set-font-weight-dec", inc: "set-font-weight-inc" },
            font_weight.to_string(),
            font_weight == plugins_md::BODY_FONT_WEIGHT,
            pal,
            locale,
            cx,
            |this, step, cx| {
                let next = match step {
                    Step::Reset => plugins_md::BODY_FONT_WEIGHT,
                    Step::By(n) => (f32::from(this.body_font_weight()) + f32::from(plugins_md::BODY_FONT_WEIGHT_STEP) * n) as u16,
                };
                this.set_body_font_weight(next, cx);
            },
        );

        let page_width_key = menu_key("settings-dd-page-width", 0);
        let page_width_control = self
            .menu_trigger(
                page_width_key,
                settings_dropdown_trigger(
                    "set-page-width-dropdown",
                    page_width_label(locale, self.prefs.page_width),
                    self.app_menu_key() == Some(page_width_key),
                    pal,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let loc = Self::locale(cx);
                    let cur = this.prefs.page_width;
                    let entries = storage::PageWidth::ALL
                        .into_iter()
                        .map(|w| {
                            MenuEntry::item(page_width_label(loc, w), move |this, _, cx| {
                                this.set_page_width(w, cx);
                            })
                            .checked(cur == w)
                        })
                        .collect();
                    this.toggle_trigger_menu(page_width_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        // ---- 显示：字号、行高、字重、页宽、格式工具栏、块源码 ----
        let display_group = settings_group(
            locale.text("settings_group_display"),
            vec![
                settings_row(
                    locale.text("reader_font_size").to_string(),
                    Some(locale.text("settings_font_size_desc").to_string()),
                    font_control,
                    pal,
                ),
                settings_row(
                    locale.text("settings_line_height").to_string(),
                    Some(locale.text("settings_line_height_desc").to_string()),
                    line_height_control,
                    pal,
                ),
                settings_row(
                    locale.text("settings_font_weight").to_string(),
                    Some(locale.text("settings_font_weight_desc").to_string()),
                    weight_control,
                    pal,
                ),
                settings_row(
                    locale.text("page_width").to_string(),
                    Some(locale.text("settings_page_width_desc").to_string()),
                    page_width_control,
                    pal,
                ),
                settings_row(
                    locale.text("menu_format_bar").to_string(),
                    Some(locale.text("settings_format_bar_desc").to_string()),
                    Switch::new("set-format-bar")
                        .small()
                        .checked(self.prefs.format_bar_open)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.set_format_bar_open(*checked, cx);
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_show_block_source").to_string(),
                    Some(locale.text("settings_show_block_source_desc").to_string()),
                    Switch::new("set-show-block-source")
                        .small()
                        .checked(self.prefs.show_block_markdown_source)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.show_block_markdown_source = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
            ],
            pal,
            card_shadow,
        );

        // ---- 编辑：成对符号、Emoji 补全、复制行为 ----
        let editing_group = settings_group(
            locale.text("settings_group_editing"),
            vec![
                settings_row(
                    locale.text("settings_pair_brackets").to_string(),
                    Some(locale.text("settings_pair_brackets_desc").to_string()),
                    Switch::new("set-pair-brackets")
                        .small()
                        .checked(self.prefs.auto_pair_brackets)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.auto_pair_brackets = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_pair_markdown").to_string(),
                    Some(locale.text("settings_pair_markdown_desc").to_string()),
                    Switch::new("set-pair-markdown")
                        .small()
                        .checked(self.prefs.auto_pair_markdown)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.auto_pair_markdown = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_emoji_autocomplete").to_string(),
                    Some(locale.text("settings_emoji_autocomplete_desc").to_string()),
                    Switch::new("set-emoji-ac")
                        .small()
                        .checked(self.prefs.emoji_autocomplete)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.emoji_autocomplete = *checked;
                            if !*checked {
                                this.overlay.emoji_autocomplete = None;
                            }
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_spell_check").to_string(),
                    Some(if self.spell.borrow().no_dictionary {
                        locale.text("settings_spell_no_dictionary").to_string()
                    } else {
                        locale.text("settings_spell_check_desc").to_string()
                    }),
                    Switch::new("set-spell-check")
                        .small()
                        .checked(self.prefs.spell_check)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.set_spell_check(*checked, cx);
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_copy_markdown").to_string(),
                    Some(locale.text("settings_copy_markdown_desc").to_string()),
                    Switch::new("set-copy-md")
                        .small()
                        .checked(self.prefs.copy_markdown_by_default)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.copy_markdown_by_default = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_paste_convert_html").to_string(),
                    Some(locale.text("settings_paste_convert_html_desc").to_string()),
                    Switch::new("set-paste-html")
                        .small()
                        .checked(self.prefs.paste_convert_html)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.paste_convert_html = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_copy_line_no_sel").to_string(),
                    Some(locale.text("settings_copy_line_no_sel_desc").to_string()),
                    Switch::new("set-copy-line")
                        .small()
                        .checked(self.prefs.copy_cut_line_without_selection)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.copy_cut_line_without_selection = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
            ],
            pal,
            card_shadow,
        );

        // ---- 源码格式：新文件换行符、默认缩进（2 / 4 空格 + 对齐缩进 + 实时预览） ----
        let eol_cur = self.prefs.default_line_ending;
        let eol_pill = |id: &'static str, label: &'static str, active: bool, target: storage::DefaultLineEnding, cx: &mut Context<Self>| {
            div()
                .id(id)
                .h(px(28.))
                .px(px(11.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.5))
                .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                .text_color(if active { pal.text } else { pal.text_muted })
                .when(active, |d| {
                    d.bg(pal.card_surface)
                        .border_1()
                        .border_color(pal.border)
                })
                .when(!active, |d| d.hover(move |s| s.text_color(pal.text)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.prefs.default_line_ending != target {
                        this.prefs.default_line_ending = target;
                        storage::save_prefs(&this.prefs);
                        cx.notify();
                    }
                }))
                .child(label)
        };
        let eol_control = h_flex()
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(pal.muted_surface)
            .child(eol_pill(
                "set-eol-lf",
                "LF (Unix)",
                eol_cur == storage::DefaultLineEnding::Lf,
                storage::DefaultLineEnding::Lf,
                cx,
            ))
            .child(eol_pill(
                "set-eol-crlf",
                "CRLF (Windows)",
                eol_cur == storage::DefaultLineEnding::Crlf,
                storage::DefaultLineEnding::Crlf,
                cx,
            ))
            .into_any_element();

        let indent_val = if self.prefs.default_indent == 4 { 4 } else { 2 };
        let indent_label = if indent_val == 4 { "4" } else { "2" };
        let indent_key = menu_key("settings-dd-indent", 0);
        let indent_dropdown = self
            .menu_trigger(
                indent_key,
                settings_dropdown_trigger(
                    "set-indent-dropdown",
                    indent_label,
                    self.app_menu_key() == Some(indent_key),
                    pal,
                )
                .min_w(px(96.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let cur = if this.prefs.default_indent == 4 { 4 } else { 2 };
                    let entries = vec![
                        MenuEntry::item("2", |this, _, cx| {
                            this.prefs.default_indent = 2;
                            this.doc.set_indent_prefs(2, this.prefs.align_indent);
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        })
                        .checked(cur == 2),
                        MenuEntry::item("4", |this, _, cx| {
                            this.prefs.default_indent = 4;
                            this.doc.set_indent_prefs(4, this.prefs.align_indent);
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        })
                        .checked(cur == 4),
                    ];
                    this.toggle_trigger_menu(indent_key, Anchor::TopRight, entries, cx);
                })),
            )
            .into_any_element();

        let indent_preview = indent_preview(indent_val, self.prefs.align_indent);
        let indent_preview_row = div()
            .px(px(20.))
            .py(px(12.))
            .child(
                div()
                    .w_full()
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(px(8.))
                    .bg(pal.muted_surface)
                    .border_1()
                    .border_color(pal.subtle_border)
                    .font(theme::mono_font())
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(pal.text_muted)
                    .child(indent_preview),
            )
            .into_any_element();

        let source_group = settings_group(
            locale.text("settings_group_source_format"),
            vec![
                settings_row(
                    locale.text("settings_default_eol").to_string(),
                    None,
                    eol_control,
                    pal,
                ),
                settings_row(
                    locale.text("settings_default_indent").to_string(),
                    Some(locale.text("settings_default_indent_desc").to_string()),
                    indent_dropdown,
                    pal,
                ),
                settings_row(
                    locale.text("settings_align_indent").to_string(),
                    Some(locale.text("settings_align_indent_desc").to_string()),
                    Switch::new("set-align-indent")
                        .small()
                        .checked(self.prefs.align_indent)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.align_indent = *checked;
                            this.doc
                                .set_indent_prefs(this.prefs.default_indent, this.prefs.align_indent);
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                indent_preview_row,
            ],
            pal,
            card_shadow,
        );

        let any_writing_mode = self.prefs.focus_mode || self.prefs.typewriter_mode;
        let writing_group = settings_group(
            locale.text("settings_group_writing"),
            vec![
                settings_row(
                    locale.text("reader_focus_mode").to_string(),
                    Some(locale.text("settings_focus_mode_desc").to_string()),
                    Switch::new("set-focus-mode")
                        .small()
                        .checked(self.prefs.focus_mode)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.focus_mode = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("reader_typewriter_mode").to_string(),
                    Some(locale.text("settings_typewriter_desc").to_string()),
                    Switch::new("set-typewriter-mode")
                        .small()
                        .checked(self.prefs.typewriter_mode)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.typewriter_mode = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_typewriter_center").to_string(),
                    Some(locale.text("settings_typewriter_center_desc").to_string()),
                    Switch::new("set-typewriter-center")
                        .small()
                        .checked(self.prefs.typewriter_keep_center)
                        .on_change(cx.listener(|this, checked: &bool, _, cx| {
                            this.prefs.typewriter_keep_center = *checked;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
                settings_row(
                    locale.text("settings_disable_writing_modes").to_string(),
                    None,
                    action_button("set-disable-writing-modes")
                        .outline()
                        .disabled(!any_writing_mode)
                        .label(locale.text("settings_disable_writing_modes_btn"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.prefs.focus_mode = false;
                            this.prefs.typewriter_mode = false;
                            storage::save_prefs(&this.prefs);
                            cx.notify();
                        }))
                        .into_any_element(),
                    pal,
                ),
            ],
            pal,
            card_shadow,
        );

        let wb_installed = crate::whiteboard::platform::is_hand_font_installed();
        let wb_size_text = crate::whiteboard::platform::hand_font_file_size()
            .map(|b| format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)))
            .unwrap_or_else(|| "—".to_string());
        let wb_font_desc = if let Some(err) = &self.home.wb_font_error {
            let reason = err.display(locale);
            if self.home.wb_font_download_failed {
                locale.format("settings_wb_hand_font_download_failed", "reason", &reason)
            } else {
                reason
            }
        } else if wb_installed {
            locale.format("settings_wb_hand_font_installed", "size", &wb_size_text)
        } else {
            locale.text("settings_wb_hand_font_missing").to_string()
        };
        let wb_downloading = self.home.wb_font_downloading;
        let wb_download_failed = self.home.wb_font_download_failed;
        let wb_dl_label = if wb_downloading {
            locale.format("settings_wb_hand_font_downloading", "pct", &self.home.wb_font_download_pct)
        } else {
            locale.text("settings_wb_hand_font_download").to_string()
        };
        // 从白板跳过来的：装好字体后主按钮就是「返回白板」，没装也能随时回去
        let wb_return = self.whiteboard_return.is_some().then(|| {
            let btn = action_button("set-wb-font-return")
                .icon(Icon::default().path("icons/arrow-left.svg"))
                .label(locale.text("settings_wb_return"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.return_to_whiteboard(window, cx);
                }));
            if wb_installed { btn.primary() } else { btn.outline() }
        });
        let wb_font_controls: AnyElement = if wb_installed {
            h_flex()
                .items_center()
                .gap(px(8.))
                .children(wb_return)
                .child(
                    action_button("set-wb-font-open-dir")
                        .outline()
                        .label(locale.text("settings_wb_hand_font_open_dir"))
                        .on_click(cx.listener(|_, _, _, _| {
                            if let Some(dir) = crate::whiteboard::platform::hand_font_dir() {
                                let _ = std::fs::create_dir_all(&dir);
                                #[cfg(windows)]
                                platform::open_folder_in_explorer(&dir);
                            }
                        })),
                )
                .child(
                    action_button("set-wb-font-remove")
                        .outline()
                        .label(locale.text("settings_wb_hand_font_remove"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            match crate::whiteboard::platform::remove_hand_font() {
                                Ok(()) => {
                                    crate::media::whiteboard_engine::clear_memory_caches();
                                    this.last_whiteboard_preview.borrow_mut().clear();
                                    this.home.wb_font_error = None;
                                    this.home.wb_font_download_failed = false;
                                    window.push_notification(
                                        Notification::success(
                                            Self::locale(cx).text("settings_wb_hand_font_removed_notice"),
                                        ),
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    this.home.wb_font_error = Some(err);
                                    this.home.wb_font_download_failed = false;
                                }
                            }
                            cx.notify();
                        })),
                )
                .into_any_element()
        } else {
            let dl_btn = action_button("set-wb-font-download")
                .disabled(wb_downloading)
                .label(wb_dl_label)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.start_download_whiteboard_hand_font(window, cx);
                }));
            let dl_btn = if wb_download_failed {
                dl_btn.outline()
            } else {
                dl_btn.primary()
            };
            let import_btn = action_button("set-wb-font-import")
                .disabled(wb_downloading)
                .label(locale.text("settings_wb_hand_font_import"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.import_local_whiteboard_hand_font(window, cx);
                }));
            let import_btn = if wb_download_failed {
                import_btn.primary()
            } else {
                import_btn.outline()
            };
            h_flex()
                .items_center()
                .gap(px(8.))
                .child(dl_btn)
                .when(wb_downloading, |row| {
                    row.child(
                        action_button("set-wb-font-cancel")
                            .outline()
                            .label(locale.text("cancel"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(flag) = &this.home.wb_font_cancel {
                                    flag.store(true, std::sync::atomic::Ordering::Relaxed);
                                }
                                cx.notify();
                            })),
                    )
                })
                .when(!wb_downloading, |row| row.child(import_btn))
                .children(wb_return)
                .into_any_element()
        };
        let wb_storage_desc = if self.is_picgo_upload_enabled() {
            locale.text("settings_wb_storage_desc_picgo")
        } else {
            locale.text("settings_wb_storage_desc_inline")
        };
        let whiteboard_group = v_flex()
            .w_full()
            .gap(px(6.))
            .child(settings_group(
                locale.text("settings_wb_section"),
                vec![settings_row(
                    locale.text("settings_wb_hand_font").to_string(),
                    Some(wb_font_desc),
                    wb_font_controls,
                    pal,
                )],
                pal,
                card_shadow,
            ))
            .child(
                div()
                    .px(px(4.))
                    .text_size(px(12.))
                    .text_color(pal.text_muted)
                    .child(wb_storage_desc),
            )
            .into_any_element();

        v_flex()
            .w_full()
            .gap(px(20.))
            .child(display_group)
            .child(editing_group)
            .child(source_group)
            .child(writing_group)
            .child(whiteboard_group)
            .into_any_element()
    }

    fn start_download_whiteboard_hand_font(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.home.wb_font_downloading {
            return;
        }
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.home.wb_font_downloading = true;
        self.home.wb_font_download_pct = 0;
        self.home.wb_font_cancel = Some(cancel.clone());
        self.home.wb_font_error = None;
        self.home.wb_font_download_failed = false;
        cx.notify();

        let (tx, mut rx) = futures::channel::mpsc::unbounded::<u8>();
        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(pct) = rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    if this.home.wb_font_download_pct != pct {
                        this.home.wb_font_download_pct = pct;
                        cx.notify();
                    }
                });
            }
        })
        .detach();

        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_spawn(async move {
                    let mut last_pct = 0u8;
                    crate::whiteboard::platform::download_hand_font_with_progress(
                        cancel,
                        move |done, total| {
                            let pct = total
                                .filter(|&t| t > 0)
                                .map_or(0, |t| ((done.saturating_mul(100)) / t).min(99) as u8);
                            if pct != last_pct {
                                last_pct = pct;
                                let _ = tx.unbounded_send(pct);
                            }
                        },
                    )
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.home.wb_font_downloading = false;
                this.home.wb_font_cancel = None;
                match res {
                    Ok(_) => {
                        this.home.wb_font_download_pct = 100;
                        this.home.wb_font_error = None;
                        this.home.wb_font_download_failed = false;
                        crate::media::whiteboard_engine::clear_memory_caches();
                        this.last_whiteboard_preview.borrow_mut().clear();
                        window.push_notification(
                            Notification::success(this.wb_font_installed_notice(cx)),
                            cx,
                        );
                    }
                    Err(crate::whiteboard::WbError::FontDownloadCancelled) => {
                        this.home.wb_font_error = None;
                        this.home.wb_font_download_failed = false;
                    }
                    Err(err) => {
                        this.home.wb_font_error = Some(err);
                        this.home.wb_font_download_failed = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 字体装好的提示：从白板过来的顺带告诉用户可以点按钮回去
    fn wb_font_installed_notice(&self, cx: &Context<Self>) -> String {
        let locale = Self::locale(cx);
        if self.whiteboard_return.is_some() {
            locale.text("settings_wb_hand_font_installed_return_notice").to_string()
        } else {
            locale.text("settings_wb_hand_font_installed_notice").to_string()
        }
    }

    fn import_local_whiteboard_hand_font(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = Self::locale(cx).text("settings_wb_hand_font_import");
        let dialog = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = dialog.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let res = cx
                .background_spawn(async move {
                    crate::whiteboard::platform::install_hand_font_from_path(&path)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                match res {
                    Ok(_) => {
                        this.home.wb_font_error = None;
                        this.home.wb_font_download_failed = false;
                        crate::media::whiteboard_engine::clear_memory_caches();
                        this.last_whiteboard_preview.borrow_mut().clear();
                        window.push_notification(
                            Notification::success(this.wb_font_installed_notice(cx)),
                            cx,
                        );
                    }
                    Err(err) => {
                        this.home.wb_font_error = Some(err);
                        this.home.wb_font_download_failed = false;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::indent_preview;
    use crate::markdown::richtext::RichDoc;

    #[test]
    fn indent_preview_matches_what_is_saved() {
        for (width, align) in [(2, false), (2, true), (4, false), (4, true)] {
            let mut doc = RichDoc::from_markdown("- List item\n  1. sub-item\n\n     line2\n", None);
            doc.set_indent_prefs(width, align);
            let saved = doc.regenerate_all().replace("\n\n", "\n");
            assert_eq!(indent_preview(usize::from(width), align), saved.trim_end(), "{width} {align}");
        }
    }
}
