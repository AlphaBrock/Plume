//! 块级交互控件：高亮提示块（Alert）、代码块头与语言选择浮层、源码块头，以及超链接/图片行内属性条。


use gpui_kit::{
    Anchor, AnyElement, ClipboardItem, Context, Focusable, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window, div, point, px,
    rgb,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{Disableable, Icon, Selectable, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::prelude::*;

use crate::markdown::lang;
use crate::markdown::richtext::{LeafAddr, RichBlock, clamp_str_boundary};
use crate::media::image_cache;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::ui::text_field;
use crate::ui::theme::{self, Palette};
use crate::workspace::chrome::menu::{
    floating_toolbar, menu_key, tool_cell, tool_divider, tool_icon, tool_icon_btn, tool_tip,
    toolbar_input_box,
};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::EmojiTarget;
use gpui_kit::{SharedString, TextAlign, TextRun};

/// 统一代码块标题栏高度（展开态与折叠态共享同一行，图标与语言标签零位移）
const CODE_HEADER_H: f32 = 36.0;
/// 代码块标题栏内控件高度
const CODE_CTRL_H: f32 = 24.0;
/// 代码块圆角（在编辑器内容密度下略微收敛圆角）
pub(crate) const CODE_RADIUS: f32 = 12.0;

impl MarkdownWorkspace {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn wrap_alert_card(
        &self,
        block: &RichBlock,
        block_id: u64,
        mut rendered: AnyElement,
        is_cursor_in_this: bool,
        dark: bool,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> AnyElement {
            // 交互式提示块卡片：支持点击图标切换任意 Emoji，点击类型标签切换 5 种提示风格
            if let RichBlock::Alert { kind, emoji, .. } = block {
                let alert_kind = *kind;
                let (accent, tint_bg) = alert_kind.colors(dark);
                let custom_emoji = emoji.clone();
                let emoji_tip = locale.text("tip_callout_emoji");

                let icon_trigger = Button::new(("alert-emoji-btn", block_id))
                    .ghost()
                    .flex_none()
                    .size(px(28.))
                    .p_0()
                    .rounded(px(7.))
                    .tooltip(emoji_tip)
                    .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                        cx.stop_propagation();
                        let pos = ev.position();
                        let anchor = point(pos.x, pos.y + px(14.));
                        this.open_emoji_picker(
                            EmojiTarget::AlertBlock(block_id),
                            anchor,
                            window,
                            cx,
                        );
                    }))
                    .child(match custom_emoji {
                        Some(em) => div()
                            .text_size(px(19.))
                            .line_height(px(24.))
                            .child(em)
                            .into_any_element(),
                        None => Icon::default()
                            .path(alert_kind.icon_path())
                            .size(px(16.5))
                            .text_color(accent)
                            .into_any_element(),
                    });

                let style_switcher = Button::new(("alert-kind-btn", block_id))
                    .ghost()
                    .xsmall()
                    .label(alert_kind.label())
                    .dropdown_caret(true)
                    .text_color(accent)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let entries = this.alert_kind_menu(block_id, alert_kind, cx);
                        this.toggle_trigger_menu(menu_key("alert-kind", block_id), Anchor::TopLeft, entries, cx);
                    }));
                let style_switcher = self.menu_trigger(menu_key("alert-kind", block_id), style_switcher);

                rendered = h_flex()
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(px(10.))
                    .px(px(14.))
                    .py(px(10.))
                    .rounded(px(10.))
                    .bg(tint_bg)
                    .border_1()
                    .border_color(accent.opacity(if is_cursor_in_this { 0.58 } else { 0.30 }))
                    .child(icon_trigger)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .child(style_switcher),
                            )
                            .child(div().w_full().min_w_0().child(rendered)),
                    )
                    .into_any_element();
            }

        rendered
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn wrap_code_and_raw_card(
        &self,
        block: &RichBlock,
        block_id: u64,
        mut rendered: AnyElement,
        is_cursor_in_this: bool,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
            // 代码块卡片：统一顶部标题栏（展开/折叠图标与语言标签位置完全一致，绝不与第一行代码重叠）
            if let RichBlock::CodeBlock { lang, code, .. } = block
                && !block.is_card_block()
            {
                let code_copy = code.clone();
                let current_lang = crate::markdown::richtext::code_lang(lang).to_string();
                let lang_spec = lang::lookup(&current_lang);
                let lang_label = lang_spec
                    .map(|s| s.label.to_string())
                    .unwrap_or_else(|| {
                        if current_lang.is_empty() {
                            "Plain Text".to_string()
                        } else {
                            current_lang.clone()
                        }
                    });
                let presenting = self.presenting();
                let is_editing_lang = !presenting && self.editing_code_lang_id == Some(block_id);
                let is_folded = !presenting && self.collapsed_code_blocks.contains(&block_id);
                let is_code_find_open = !presenting && self.code_find.block_id == Some(block_id);
                let is_active_code = !presenting && (is_cursor_in_this || is_editing_lang || is_code_find_open);
                let dark = theme::is_dark(cx);
                let can_format = crate::markdown::highlight::can_format_code(&current_lang);
                let shell_like = matches!(
                    current_lang.to_ascii_lowercase().as_str(),
                    "bash" | "sh" | "shell" | "zsh" | "fish" | "console" | "powershell" | "ps1" | "pwsh" | "bat" | "cmd"
                );
                let fallback_icon = if shell_like { "icons/terminal.svg" } else { "icons/code-xml.svg" };
                let weak_lang = cx.entity().downgrade();
                let weak_lang_content = cx.entity().downgrade();
                let lang_in_open = self.code_lang_input.clone();
                let lang_in_view = self.code_lang_input.clone();
                let active_lang_cmp = current_lang.clone();

                let lang_dropdown = Popover::new(("code-lang-pop", block_id))
                    .anchor(Anchor::TopLeft)
                    .appearance(false)
                    .p_0()
                    .open(is_editing_lang)
                    .on_open_change(move |open, window, cx| {
                        let open = *open;
                        let lang_in = lang_in_open.clone();
                        let _ = weak_lang.update(cx, |this, cx| {
                            if open {
                                this.editing_code_lang_id = Some(block_id);
                                this.with_sync_suppressed(|_| {
                                    lang_in.update(cx, |s, cx| s.set_value("", window, cx));
                                });
                                let fh = lang_in.focus_handle(cx);
                                window.defer(cx, move |window, cx| fh.focus(window, cx));
                            } else if this.editing_code_lang_id == Some(block_id) {
                                this.editing_code_lang_id = None;
                            }
                            cx.notify();
                        });
                    })
                    .trigger(CodeLangTrigger {
                        block_id,
                        spec: lang_spec,
                        fallback_icon,
                        label: lang_label.to_lowercase().into(),
                        tip: locale.text("tip_edit_code_lang"),
                        open: is_editing_lang,
                        dark,
                        pal,
                    })
                    .content(move |_, _, cx| {
                        let query = lang_in_view.read(cx).value().trim().to_string();
                        let matches = lang::filter_languages(&query);
                        let dark = theme::is_dark(cx);
                        let exact = !query.is_empty()
                            && matches.iter().any(|s| {
                                s.token.eq_ignore_ascii_case(&query)
                                    || s.label.eq_ignore_ascii_case(&query)
                            });

                        let mut items = v_flex()
                            .id(("code-lang-scroll", block_id))
                            .w(px(248.))
                            .max_h(px(280.))
                            .px(px(6.))
                            .pb(px(6.))
                            .gap(px(1.));

                        for (ix, spec) in matches.into_iter().enumerate() {
                            let is_active = active_lang_cmp.eq_ignore_ascii_case(spec.token)
                                || (active_lang_cmp.is_empty() && spec.token == "text");
                            let token = spec.token.to_string();
                            let w_pick = weak_lang_content.clone();
                            let icon_el = crate::workspace::overlays::slash_menu::render_lang_icon(spec, 16.0, dark);
                            items = items.child(
                                h_flex()
                                    .id(("code-lang-opt", block_id * 100 + ix as u64))
                                    .items_center()
                                    .justify_between()
                                    .gap(px(9.))
                                    .px(px(10.))
                                    .py(px(7.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .text_size(px(13.5))
                                    .line_height(px(20.))
                                    .font_weight(if is_active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(pal.text)
                                    .when(is_active, |d| d.bg(pal.muted_surface))
                                    .hover(move |s| s.bg(pal.hover_bg))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(move |_, window, cx| {
                                        let tok = token.clone();
                                        let _ = w_pick.update(cx, |this, cx| {
                                            this.apply_code_lang_by_id(block_id, tok, window, cx);
                                        });
                                    })
                                    .child(icon_el)
                                    .child(div().flex_1().min_w_0().truncate().child(spec.label))
                                    .when(is_active, |d| {
                                        d.child(
                                            Icon::default()
                                                .path("icons/check.svg")
                                                .size(px(15.))
                                                .flex_shrink_0()
                                                .text_color(pal.accent),
                                        )
                                    }),
                            );
                        }

                        if !query.is_empty() && !exact {
                            let custom = query.clone();
                            let w_custom = weak_lang_content.clone();
                            let custom_lbl =
                                locale.format("code_lang_use_custom", "lang", &query);
                            items = items.child(
                                h_flex()
                                    .id(("code-lang-custom", block_id))
                                    .items_center()
                                    .gap(px(8.))
                                    .px(px(10.))
                                    .py(px(7.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .text_size(px(14.))
                                    .line_height(px(20.))
                                    .text_color(pal.accent)
                                    .hover(move |s| s.bg(pal.hover_bg))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_click(move |_, window, cx| {
                                        let tok = custom.clone();
                                        let _ = w_custom.update(cx, |this, cx| {
                                            this.apply_code_lang_by_id(block_id, tok, window, cx);
                                        });
                                    })
                                    .child(
                                        Icon::default()
                                            .path("icons/plus.svg")
                                            .size(px(15.))
                                            .text_color(pal.accent),
                                    )
                                    .child(custom_lbl),
                            );
                        }

                        let card = theme::floating_panel(cx)
                            .w(px(248.))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            // 输入框有自己的右键菜单，不再冒泡到编辑区弹第二个
                            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                            .child(
                                div().p(px(8.)).text_size(px(14.)).line_height(px(20.)).child(
                                    div()
                                        .w_full()
                                        .rounded(px(7.))
                                        .bg(pal.paper_bg)
                                        .border_1()
                                        .border_color(pal.border)
                                        .px(px(2.))
                                        .child(
                                            text_field::popover_field(
                                                &lang_in_view,
                                                text_field::input(&lang_in_view)
                                                    .small()
                                                    .appearance(false)
                                                    .bordered(false)
                                                    .cleanable(true)
                                                    .prefix(
                                                        Icon::default()
                                                            .path("icons/search.svg")
                                                            .size(px(15.))
                                                            .text_color(pal.text_dimmed),
                                                    ),
                                            ),
                                        ),
                                ),
                            )
                            .child(items.overflow_y_scrollbar());
                        motion::animate_menu_dir(
                            card,
                            ("code-lang-anim", block_id),
                            motion::PopoverDirection::Down(6.0),
                        )
                    });

                // 统一标题栏：左侧固定语言图标与名称（折叠时其右侧追加折叠行数提示，零位移），
                // 右侧固定顺序「块内查找 → 格式化（支持时）→ 复制 → 折叠/展开」，展开与折叠状态逐像素对齐，
                // 且标题栏独立占行，绝不再浮叠或裁切第一行代码。
                let line_count = code.lines().count().max(1);
                let find_btn = Button::new(("code-find-btn", block_id))
                    .ghost()
                    .xsmall()
                    .selected(is_code_find_open)
                    .icon(
                        Icon::default()
                            .path("icons/search.svg")
                            .size(px(14.))
                            .text_color(if is_code_find_open { pal.accent } else { pal.text_muted }),
                    )
                    .tooltip(locale.text("tip_code_find"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_code_find(block_id, window, cx);
                    }));
                let format_btn = can_format.then(|| {
                    Button::new(("code-format-btn", block_id))
                        .ghost()
                        .xsmall()
                        .icon(
                            Icon::default()
                                .path("icons/wand-sparkles.svg")
                                .size(px(14.))
                                .text_color(pal.text_muted),
                        )
                        .tooltip(locale.text("tip_format_code"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.format_code_block_by_id(block_id, window, cx);
                        }))
                });
                let copy_btn = Clipboard::new(("code-copy-btn", block_id))
                    .value(code_copy.clone())
                    .tooltip(locale.text("copy"));
                let fold_btn = Button::new(("code-fold-toggle", block_id))
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::default()
                            .path(if is_folded { "icons/unfold-vertical.svg" } else { "icons/fold-vertical.svg" })
                            .size(px(14.))
                            .text_color(pal.text_muted),
                    )
                    .tooltip(if is_folded { locale.text("tip_unfold_code") } else { locale.text("tip_fold_code") })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let will_fold = !this.collapsed_code_blocks.remove(&block_id);
                        if will_fold {
                            this.collapsed_code_blocks.insert(block_id);
                            if this.code_find.block_id == Some(block_id) {
                                this.close_code_find(true, window, cx);
                            }
                        }
                        let next_epoch = this
                            .code_fold_anim
                            .map_or(1, |(_, ep, _)| ep.wrapping_add(1));
                        this.code_fold_anim = Some((block_id, next_epoch, std::time::Instant::now()));
                        cx.notify();
                    }));

                let lang_left: AnyElement = if presenting {
                    let icon_el: AnyElement = match lang_spec {
                        Some(s) => crate::workspace::overlays::slash_menu::render_lang_icon(s, 14.0, dark),
                        None => Icon::default()
                            .path(fallback_icon)
                            .size(px(14.))
                            .flex_shrink_0()
                            .text_color(pal.text_muted.opacity(0.8))
                            .into_any_element(),
                    };
                    h_flex()
                        .min_w_0()
                        .h(px(CODE_CTRL_H))
                        .px(px(7.))
                        .items_center()
                        .gap(px(5.))
                        .font(crate::ui::theme::mono_font())
                        .text_size(px(12.5))
                        .text_color(pal.text_muted)
                        .child(icon_el)
                        .child(div().min_w_0().truncate().child(lang_label.to_lowercase()))
                        .into_any_element()
                } else {
                    lang_dropdown.into_any_element()
                };

                let header_bar = h_flex()
                    .w_full()
                    .h(px(CODE_HEADER_H))
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .pl(px(10.))
                    .pr(px(8.))
                    .bg(pal.code_header_bg)
                    .when(!is_folded || is_code_find_open, |d| {
                        d.border_b_1().border_color(pal.subtle_border)
                    })
                    .when(!presenting, |d| {
                        d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    })
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .items_center()
                            .gap(px(6.))
                            .child(lang_left)
                            .when(is_folded, |d| {
                                d.child(
                                    div()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .text_size(px(12.))
                                        .text_color(pal.text_dimmed)
                                        .child(locale.format("code_folded_lines", "n", &line_count.to_string())),
                                )
                            }),
                    )
                    .when(!presenting, |d| {
                        d.child(
                            h_flex()
                                .flex_none()
                                .items_center()
                                .gap(px(2.))
                                .child(find_btn)
                                .when_some(format_btn, |d, b| d.child(b))
                                .child(copy_btn)
                                .child(fold_btn),
                        )
                    });

                let fold_anim_epoch = self
                    .code_fold_anim
                    .filter(|(id, _, started)| {
                        *id == block_id
                            && started.elapsed() < std::time::Duration::from_millis(320)
                    })
                    .map(|(_, ep, _)| ep);

                let code_find_bar = is_code_find_open
                    .then(|| self.render_code_find_bar(block_id, pal, locale, window, cx));

                // 一圈细边和页面区分；块内查找激活时轻强调边以明确作用范围，编辑时加深一档中性灰
                let card_border = if is_code_find_open {
                    pal.accent.opacity(0.55)
                } else if is_active_code {
                    pal.text_dimmed.opacity(0.45)
                } else {
                    pal.code_border
                };
                let card = v_flex()
                    .w_full()
                    .min_w_0()
                    .rounded(px(CODE_RADIUS))
                    .bg(pal.code_bg)
                    .border_1()
                    .border_color(card_border)
                    .when(!presenting && !is_active_code, |d| {
                        d.hover(move |s| s.border_color(pal.text_dimmed.opacity(0.3)))
                    })
                    .overflow_hidden()
                    .child(header_bar)
                    .when_some(code_find_bar, |d, bar| d.child(bar))
                    .when(!is_folded, |d| {
                        let body = div().w_full().min_w_0().child(rendered);
                        if let Some(ep) = fold_anim_epoch {
                            d.child(motion::animate_popover_dir(
                                body,
                                ("code-unfold-anim", ep as usize),
                                motion::PopoverDirection::Down(6.0),
                            ))
                        } else {
                            d.child(body)
                        }
                    });

                rendered = card.into_any_element();
            }

            let raw_meta = match block {
                RichBlock::MathBlock { .. } => Some(("icons/sigma.svg", Hsla::from(rgb(0xec4899)), locale.text("block_math"))),
                RichBlock::HtmlBlock { .. } if block.video_src().is_none() => {
                    Some(("icons/code-xml.svg", Hsla::from(rgb(0xf97316)), locale.text("block_html")))
                }
                RichBlock::Definition { .. } => Some(("icons/link.svg", pal.accent, locale.text("block_definition"))),
                _ => None,
            };
            if let (Some((icon_path, icon_color, label)), Some(raw)) = (raw_meta, block.raw_text()) {
                let raw_copy = raw.clone();
                let copy_tip = locale.text("copy");
                let copied_msg = locale.text("copied_notice").to_string();
                let copy_btn = div()
                    .id(("raw-copy-btn", block_id))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_color(pal.text_muted)
                    .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(copy_tip).build(window, cx)
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |_this, _, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(raw_copy.clone()));
                        window.push_notification(Notification::success(copied_msg.clone()), cx);
                    }))
                    .child(Icon::default().path("icons/copy.svg").size(px(14.)));

                let header_bar = h_flex()
                    .w_full()
                    .h(px(34.))
                    .items_center()
                    .justify_between()
                    .px(px(12.))
                    .bg(pal.code_header_bg)
                    .border_b_1()
                    .border_color(pal.subtle_border)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Icon::default()
                                    .path(icon_path)
                                    .size(px(13.5))
                                    .text_color(icon_color),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text_muted)
                                    .child(label),
                            ),
                    )
                    .child(copy_btn);

                rendered = v_flex()
                    .w_full()
                    .min_w_0()
                    .rounded(px(CODE_RADIUS))
                    .bg(pal.code_bg)
                    .border_1()
                    .border_color(if is_cursor_in_this {
                        pal.accent.opacity(0.65)
                    } else {
                        pal.code_border
                    })
                    .overflow_hidden()
                    .child(header_bar)
                    .child(div().w_full().min_w_0().child(rendered))
                    .into_any_element();
            }

        rendered
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn attach_block_inline_bars(
        &self,
        mut item_box: gpui_kit::Stateful<gpui_kit::Div>,
        idx: usize,
        block_id: u64,
        active_link_info: &Option<(usize, String)>,
        pal: Palette,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
            // 光标位于超链接内时，展示与格式栏同一套风格的链接操作条（打开 / 编辑 / 移除链接）
            if let Some((link_blk, link_url)) = active_link_info.as_ref()
                && *link_blk == idx && self.selected_byte_range().is_empty() && self.selected_image.is_none()
            {
                let open_url = link_url.clone();
                item_box = item_box.child(motion::animate_popover_dir(
                    h_flex()
                        .mt(px(6.))
                        .child(
                            floating_toolbar(cx, true)
                                .max_w(px(560.))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .h(px(30.))
                                        .items_center()
                                        .gap(px(6.))
                                        .pl(px(8.))
                                        .pr(px(4.))
                                        .child(
                                            Icon::default()
                                                .path(if link_url.starts_with("[[") {
                                                    "icons/file-text.svg"
                                                } else {
                                                    "icons/globe.svg"
                                                })
                                                .size(px(15.))
                                                .flex_shrink_0()
                                                .text_color(pal.accent),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(12.5))
                                                .text_color(pal.text_muted)
                                                .child(link_url.clone()),
                                        ),
                                )
                                .child(tool_divider(pal))
                                .child(
                                    tool_cell(("lnk-open", block_id), pal, false)
                                        .child(tool_icon("icons/external-link.svg"))
                                        .child(locale.text("link_open"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_document_link(&open_url, None, window, cx);
                                        })),
                                )
                                .child(
                                    tool_cell(("lnk-edit", block_id), pal, false)
                                        .child(tool_icon("icons/pencil.svg"))
                                        .child(locale.text("link_edit"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.open_link_dialog(window, cx);
                                        })),
                                )
                                .child(
                                    tool_icon_btn(
                                        ("lnk-remove", block_id),
                                        pal,
                                        false,
                                        "icons/unlink.svg",
                                        locale.text("link_remove"),
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| this.remove_link(window, cx))),
                                ),
                        ),
                    ("lnk-bar-anim", block_id),
                    motion::PopoverDirection::Down(6.0),
                ));
            }

            // 选中图片时在块下方展示属性工具条；表格单元格里的图片改由浮动栏贴着图片显示
            // （见 `render_table_image_floating_bar`），否则表格一长工具条就被挤到屏幕外
            if let Some((img_addr, img_piece_idx)) = self.selected_image
                && img_addr.block_index() == idx
                && matches!(img_addr, LeafAddr::Block(_))
            {
                let img_anim_key = (block_id as usize)
                    .wrapping_mul(31)
                    .wrapping_add(img_piece_idx);
                item_box = item_box.child(motion::animate_popover_dir(
                    self.image_props_toolbar(img_addr, img_piece_idx, block_id, pal, locale, cx)
                        .mt(px(6.)),
                    ("img-props-bar-anim", img_anim_key),
                    motion::PopoverDirection::Down(6.0),
                ));
            }

        item_box
    }

    /// 移除光标处的链接，保留文字
    pub(in crate::workspace) fn remove_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let change = self.cursor_leaf.and_then(|addr| {
            let (src, caret) = self.doc.leaf_rich_text(addr)?.unlink_change(self.cursor_head.index)?;
            Some((addr, src, caret))
        });
        if let Some((addr, src, caret)) = change {
            self.replace_leaf_source(addr, src, caret);
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// 图片属性工具条：与格式栏同一套风格，支持编辑 alt/url、放大查看、复制图片像素、复制 Markdown 与带反馈重新加载
    pub(in crate::workspace) fn image_props_toolbar(
        &self,
        img_addr: LeafAddr,
        img_piece_idx: usize,
        block_id: u64,
        pal: Palette,
        locale: Locale,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let (img_alt_val, img_url_val) = self
            .doc
            .leaf_rich_text(img_addr)
            .and_then(|rt| rt.image_by_piece(img_piece_idx))
            .map(|(a, u)| (a.to_string(), u.to_string()))
            .unwrap_or_default();
        let base_dir_img = self.asset_base_dir();
        let is_reloading = image_cache::is_image_loading_or_reloading(
            &img_url_val,
            base_dir_img.as_deref(),
        );
        let animation = image_cache::get_cached_image(&img_url_val, base_dir_img.as_deref())
            .and_then(|img| img.animation.clone())
            .and_then(|animation| Some((animation.playing()?, animation)));
        let url_for_zoom = img_url_val.clone();
        let alt_for_zoom = img_alt_val.clone();
        let is_wb_svg = image_cache::cached_image_has_embedded_scene(&img_url_val, base_dir_img.as_deref())
            || crate::whiteboard::codec::svg_embed::is_excalidraw_svg_uri(&img_url_val);
        let url_for_wb = img_url_val.clone();
        let alt_for_wb = img_alt_val.clone();
        let url_for_copy = img_url_val.clone();
        let url_for_reload = img_url_val.clone();
        let md_for_copy = format!("![{img_alt_val}]({img_url_val})");

        let reload_btn: AnyElement = if is_reloading {
            tool_tip(
                div()
                    .id(("btn-img-reload", block_id))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(32.))
                    .h(px(30.))
                    .rounded(px(7.))
                    .bg(pal.muted_surface)
                    .border_1()
                    .border_color(pal.subtle_border)
                    .cursor_default()
                    .child(
                        gpui_kit::component::spinner::Spinner::new()
                            .icon(Icon::default().path("icons/refresh-cw.svg"))
                            .with_size(gpui_kit::component::Size::Size(px(16.)))
                            .color(pal.text)
                            .ease(gpui_kit::linear),
                    ),
                locale.text("image_reloading"),
            )
            .into_any_element()
        } else {
            tool_icon_btn(
                ("btn-img-reload", block_id),
                pal,
                false,
                "icons/refresh-cw.svg",
                locale.text("image_reload"),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.reload_image_with_feedback(url_for_reload.clone(), window, cx);
            }))
            .into_any_element()
        };

            floating_toolbar(cx, true)
                .flex_wrap()
                .gap(px(4.))
                .child(
                    h_flex()
                        .flex_none()
                        .h(px(30.))
                        .items_center()
                        .gap(px(5.))
                        .pl(px(7.))
                        .pr(px(3.))
                        .text_size(px(13.))
                        .text_color(pal.text_muted)
                        .child(tool_icon("icons/image.svg"))
                        .child(locale.text("image_label")),
                )
                .child(tool_divider(pal))
                .child(
                    toolbar_input_box(pal, &self.image_alt_input, None).w(px(138.)),
                )
                .child(
                    toolbar_input_box(pal, &self.image_url_input, Some("icons/link.svg"))
                        .flex_1()
                        .min_w(px(180.)),
                )
                .child(tool_divider(pal))
                .when(is_wb_svg, |bar| {
                    bar.child(
                        tool_icon_btn(
                            ("btn-img-wb-edit", block_id),
                            pal,
                            false,
                            "icons/square-pen.svg",
                            locale.text("wb_edit"),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_excalidraw_svg_image_editor(
                                block_id,
                                alt_for_wb.clone(),
                                url_for_wb.clone(),
                                window,
                                cx,
                            );
                        })),
                    )
                })
                .when_some(animation, |bar, (playing, animation)| {
                    let (icon, tip) = if playing {
                        ("icons/pause.svg", locale.text("image_anim_pause"))
                    } else {
                        ("icons/play.svg", locale.text("image_anim_play"))
                    };
                    bar.child(
                        tool_icon_btn(("btn-img-play", block_id), pal, false, icon, tip)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                animation.toggle();
                                cx.notify();
                            })),
                    )
                })
                .child(
                    tool_icon_btn(
                        ("btn-img-zoom", block_id),
                        pal,
                        false,
                        "icons/maximize-2.svg",
                        locale.text("image_zoom"),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_image_lightbox(
                            url_for_zoom.clone(),
                            alt_for_zoom.clone(),
                            window,
                            cx,
                        );
                    })),
                )
                .child(
                    tool_icon_btn(
                        ("btn-img-copy", block_id),
                        pal,
                        false,
                        "icons/copy.svg",
                        locale.text("copy_image"),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.copy_image_to_clipboard(
                            url_for_copy.clone(),
                            window,
                            cx,
                        );
                    })),
                )
                .child(
                    tool_icon_btn(
                        ("btn-img-copy-md", block_id),
                        pal,
                        false,
                        "icons/code-xml.svg",
                        locale.text("copy_markdown"),
                    )
                    .on_click(cx.listener(move |_, _, window, cx| {
                        Self::copy_with_notice(md_for_copy.clone(), window, cx);
                    })),
                )
                .child(reload_btn)
                .child(
                    tool_icon_btn(
                        "btn-img-close",
                        pal,
                        false,
                        "icons/x.svg",
                        locale.text("tab_close"),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.selected_image = None;
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    })),
                )
    }
    /// 嵌在代码块标题栏下方的局部「查找 / 替换」抽屉条（不遮挡第一行代码，与文档级查找条零冲突）。
    fn render_code_find_bar(
        &self,
        block_id: u64,
        pal: Palette,
        locale: Locale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_hits = !self.code_find.hits.is_empty();
        let query_non_empty = !self.code_find_input.read(cx).value().is_empty();
        let regex_err = self.code_find.regex_error;
        let replace_open = self.code_find.replace_open;
        let count_text = if regex_err {
            "!".to_string()
        } else if has_hits {
            format!("{} / {}", self.code_find.current + 1, self.code_find.hits.len())
        } else {
            "0 / 0".to_string()
        };
        let count_color = if regex_err || (query_non_empty && !has_hits) {
            pal.diff_removed
        } else if has_hits {
            pal.text_muted
        } else {
            pal.text_dimmed
        };

        let toggle_replace_btn = Button::new(("code-find-replace-toggle", block_id))
            .ghost()
            .xsmall()
            .compact()
            .icon(
                Icon::default()
                    .path(if replace_open {
                        "icons/chevron-down.svg"
                    } else {
                        "icons/chevron-right.svg"
                    })
                    .size(px(14.))
                    .text_color(pal.text_muted),
            )
            .tooltip(locale.text("global_toggle_replace"))
            .on_click(cx.listener(|this, _, window, cx| {
                this.code_find.replace_open = !this.code_find.replace_open;
                if this.code_find.replace_open {
                    this.code_replace_input
                        .update(cx, |s, cx| s.focus(window, cx));
                } else {
                    this.code_find_input
                        .update(cx, |s, cx| s.focus(window, cx));
                }
                cx.notify();
            }));

        let find_row = h_flex()
            .w_full()
            .items_center()
            .gap(px(6.))
            .child(div().w(px(22.)).flex_none().flex().justify_center().child(toggle_replace_btn))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .rounded(px(6.))
                    .bg(pal.paper_bg)
                    .border_1()
                    .border_color(if regex_err { pal.diff_removed } else { pal.border })
                    .px(px(2.))
                    .child(
                        text_field::input(&self.code_find_input)
                            .small()
                            .appearance(false)
                            .bordered(false)
                            .suffix(
                                h_flex()
                                    .items_center()
                                    .gap(px(1.))
                                    .child(
                                        Button::new(("code-find-case", block_id))
                                            .ghost()
                                            .xsmall()
                                            .compact()
                                            .icon(
                                                Icon::default()
                                                    .path("icons/case-sensitive.svg")
                                                    .size(px(13.5)),
                                            )
                                            .selected(self.code_find.case_sensitive)
                                            .tooltip(locale.text("find_case_sensitive"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.code_find.case_sensitive =
                                                    !this.code_find.case_sensitive;
                                                this.refresh_code_find(cx);
                                                this.scroll_to_code_find_hit(window, cx);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new(("code-find-word", block_id))
                                            .ghost()
                                            .xsmall()
                                            .compact()
                                            .icon(
                                                Icon::default()
                                                    .path("icons/whole-word.svg")
                                                    .size(px(13.5)),
                                            )
                                            .selected(self.code_find.whole_word)
                                            .tooltip(locale.text("find_whole_word"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.code_find.whole_word =
                                                    !this.code_find.whole_word;
                                                this.refresh_code_find(cx);
                                                this.scroll_to_code_find_hit(window, cx);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new(("code-find-regex", block_id))
                                            .ghost()
                                            .xsmall()
                                            .compact()
                                            .icon(
                                                Icon::default()
                                                    .path("icons/regex.svg")
                                                    .size(px(13.5)),
                                            )
                                            .selected(self.code_find.use_regex)
                                            .tooltip(locale.text("find_regex"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.code_find.use_regex =
                                                    !this.code_find.use_regex;
                                                this.refresh_code_find(cx);
                                                this.scroll_to_code_find_hit(window, cx);
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .w(px(152.))
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .px(px(4.))
                            .text_xs()
                            .font(crate::ui::theme::mono_font())
                            .text_color(count_color)
                            .child(count_text),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                Button::new(("code-find-prev", block_id))
                                    .ghost()
                                    .xsmall()
                                    .compact()
                                    .icon(Icon::default().path("icons/arrow-up.svg").size(px(13.5)))
                                    .disabled(!has_hits)
                                    .tooltip(locale.text("find_prev"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.step_code_find(false, window, cx);
                                    })),
                            )
                            .child(
                                Button::new(("code-find-next", block_id))
                                    .ghost()
                                    .xsmall()
                                    .compact()
                                    .icon(Icon::default().path("icons/arrow-down.svg").size(px(13.5)))
                                    .disabled(!has_hits)
                                    .tooltip(locale.text("find_next"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.step_code_find(true, window, cx);
                                    })),
                            )
                            .child(
                                Button::new(("code-find-close", block_id))
                                    .ghost()
                                    .xsmall()
                                    .compact()
                                    .icon(Icon::default().path("icons/x.svg").size(px(13.5)))
                                    .tooltip(locale.text("tab_close"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_code_find(true, window, cx);
                                    })),
                            ),
                    ),
            );

        let replace_row = motion::reveal_vertical(
            ("code-find-replace-reveal", block_id),
            replace_open,
            h_flex()
                .w_full()
                .pt(px(6.))
                .items_center()
                .gap(px(6.))
                // 与上方展开/收起按钮及右侧操作列等宽对齐，确保查找/替换两行输入框左右缘逐像素齐平
                .child(div().w(px(22.)).flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .rounded(px(6.))
                        .bg(pal.paper_bg)
                        .border_1()
                        .border_color(pal.border)
                        .px(px(2.))
                        .child(
                            text_field::input(&self.code_replace_input)
                                .small()
                                .appearance(false)
                                .bordered(false)
                                .cleanable(true),
                        ),
                )
                .child(
                    h_flex()
                        .w(px(152.))
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            Button::new(("code-find-replace-one", block_id))
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(Icon::default().path("icons/replace.svg").size(px(13.5)))
                                .disabled(!has_hits)
                                .tooltip(locale.text("tip_code_replace_one"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.replace_current_in_code_block(window, cx);
                                })),
                        )
                        .child(
                            Button::new(("code-find-replace-all", block_id))
                                .ghost()
                                .xsmall()
                                .compact()
                                .icon(Icon::default().path("icons/replace-all.svg").size(px(13.5)))
                                .disabled(!has_hits)
                                .tooltip(locale.text("tip_code_replace_all"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.replace_all_in_code_block(window, cx);
                                })),
                        ),
                ),
            window,
            cx,
        );

        motion::animate_popover_dir(
            v_flex()
                .id(("code-find-bar", block_id))
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .bg(pal.muted_surface)
                .border_b_1()
                .border_color(pal.subtle_border)
                .cursor_default()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(find_row)
                .child(replace_row),
            ("code-find-bar-anim", self.code_find.anim_epoch as usize),
            motion::PopoverDirection::Down(6.0),
        )
        .into_any_element()
    }
}

/// 代码块标题栏左侧的语言选择器：原版品牌图标（无品牌图标时回退通用代码/终端图标）+ 等宽小字，点开换语言
struct CodeLangTrigger {
    block_id: u64,
    spec: Option<&'static lang::LangSpec>,
    fallback_icon: &'static str,
    label: SharedString,
    tip: &'static str,
    open: bool,
    dark: bool,
    pal: Palette,
}

impl Selectable for CodeLangTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl IntoElement for CodeLangTrigger {
    type Element = AnyElement;

    fn into_element(self) -> AnyElement {
        let Self { block_id, spec, fallback_icon, label, tip, open, dark, pal } = self;
        let icon_el: AnyElement = match spec {
            Some(s) => crate::workspace::overlays::slash_menu::render_lang_icon(s, 14.0, dark),
            None => Icon::default()
                .path(fallback_icon)
                .size(px(14.))
                .flex_shrink_0()
                .text_color(pal.text_muted.opacity(0.8))
                .into_any_element(),
        };
        div()
            .id(("code-lang-btn", block_id))
            .min_w_0()
            .max_w_full()
            .overflow_hidden()
            .h(px(CODE_CTRL_H))
            .px(px(7.))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded(px(6.))
            .cursor_pointer()
            .font(crate::ui::theme::mono_font())
            .text_size(px(12.5))
            .text_color(if open { pal.text } else { pal.text_muted })
            .when(open, |d| d.bg(pal.hover_bg))
            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
            .child(icon_el)
            .child(div().min_w_0().truncate().child(label))
            .into_any_element()
    }
}

/// 代码块行号区：数字右对齐到代码左边、往左留这么宽
const CODE_GUTTER_GAP: f32 = 12.0;

impl MarkdownWorkspace {
    /// 代码块左边的行号：按本帧排好的版找每一行源码开头的位置画，长行自动换行时行号仍对着那行开头；
    /// 光标所在那行的行号深一档。折叠的代码块、Mermaid 图不画；只画可见区域里的
    pub(super) fn code_line_numbers_overlay(&self, pal: Palette) -> Option<crate::ui::wysiwyg::SurfaceOverlay> {
        let cursor = match self.cursor_leaf {
            Some(LeafAddr::Block(idx)) => Some((idx, self.cursor_head.index)),
            _ => None,
        };
        let mut blocks: Vec<(u64, Vec<usize>, Option<usize>)> = Vec::new();
        let presenting = self.presenting();
        for (idx, block) in self.doc.blocks.iter().enumerate() {
            let RichBlock::CodeBlock { id, code, .. } = block else {
                continue;
            };
            if block.is_card_block() || (!presenting && self.collapsed_code_blocks.contains(id)) {
                continue;
            }
            let Some(key) = self.doc.leaf_key_for(LeafAddr::Block(idx)) else {
                continue;
            };
            let mut starts = vec![0];
            starts.extend(code.match_indices('\n').map(|(i, _)| i + 1));
            // 末尾的换行不算新的一行（源码里代码块结尾总带一个）
            if starts.len() > 1 && starts.last() == Some(&code.len()) {
                starts.pop();
            }
            let current = cursor
                .filter(|(i, _)| *i == idx)
                .map(|(_, at)| code[..clamp_str_boundary(code, at)].matches('\n').count());
            blocks.push((key, starts, current));
        }
        if blocks.is_empty() {
            return None;
        }
        let font = crate::ui::theme::mono_font();
        Some(Box::new(move |geoms, window, cx| {
            let visible = window.content_mask().bounds;
            for (key, starts, current) in blocks {
                let Some(geom) = geoms.get(&key) else {
                    continue;
                };
                let b = geom.bounds();
                if b.bottom() < visible.top() || b.top() > visible.bottom() {
                    continue;
                }
                let line_h = geom.line_height();
                let font_size = (line_h / 1.5 * 0.9).max(px(10.));
                for (n, &at) in starts.iter().enumerate() {
                    let pos = geom.position_for_caret(Caret::new(at));
                    if pos.y + line_h < visible.top() {
                        continue;
                    }
                    if pos.y > visible.bottom() {
                        break;
                    }
                    let color = if current == Some(n) { pal.text_muted } else { pal.text_dimmed.opacity(0.55) };
                    let text: SharedString = (n + 1).to_string().into();
                    let run = TextRun {
                        len: text.len(),
                        font: font.clone(),
                        color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let shaped = window.text_system().shape_line(text, font_size, &[run], None);
                    let x = b.left() - px(CODE_GUTTER_GAP) - shaped.width;
                    let _ = shaped.paint(point(x, pos.y), line_h, TextAlign::Left, None, window, cx);
                }
            }
        }))
    }
}
