//! 块级交互控件：高亮提示块（Alert）、代码块头与语言选择浮层、源码块头，以及超链接/图片行内属性条。


use gpui_kit::{
    Anchor, AnyElement, ClipboardItem, Context, Focusable, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window, div, point, px,
    rgb,
};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::{Icon, Selectable, Sizable, WindowExt, h_flex, v_flex};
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

/// 折叠后代码块那一行的高度
const CODE_HEADER_H: f32 = 38.0;
/// 展开时右上角那组控件的高度
const CODE_CTRL_H: f32 = 24.0;
/// 代码块悬停分组名：右上角的折叠/复制按钮悬停时才出现
const CODE_CARD_GROUP: &str = "code-card";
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
        cx: &mut Context<Self>,
    ) -> AnyElement {
            // 代码块卡片：浅灰单底无横线 + 左上折叠「代码块」+ 右上语言选择与复制 + 聚焦/悬停蓝边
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
                let is_editing_lang = self.editing_code_lang_id == Some(block_id);
                let is_folded = self.collapsed_code_blocks.contains(&block_id);
                let is_active_code = is_cursor_in_this || is_editing_lang;
                let dark = theme::is_dark(cx);
                let can_format = crate::markdown::highlight::can_format_code(&current_lang);
                let weak_lang = cx.entity().downgrade();
                let weak_lang_content = cx.entity().downgrade();
                let lang_in_open = self.code_lang_input.clone();
                let lang_in_view = self.code_lang_input.clone();
                let active_lang_cmp = current_lang.clone();

                let lang_dropdown = Popover::new(("code-lang-pop", block_id))
                    .anchor(Anchor::TopRight)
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

                // 标题栏：左边语言图标 + 等宽字体的语言名（点开换语言），
                // 右边只放图标按钮（折叠、复制）；和代码正文之间一条很淡的分隔线
                let shell_like = matches!(
                    current_lang.to_ascii_lowercase().as_str(),
                    "bash" | "sh" | "shell" | "zsh" | "fish" | "console" | "powershell" | "ps1" | "pwsh" | "bat" | "cmd"
                );
                let lang_icon = if shell_like { "icons/terminal.svg" } else { "icons/code-xml.svg" };
                let line_count = code.lines().count().max(1);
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
                let fold_btn = Button::new(("code-fold-toggle", block_id))
                    .ghost()
                    .xsmall()
                    // 收起/展开用上下合拢/撑开的箭头（中间一道线），和语言名、复制一眼能分开
                    .icon(
                        Icon::default()
                            .path(if is_folded { "icons/unfold-vertical.svg" } else { "icons/fold-vertical.svg" })
                            .size(px(14.))
                            .text_color(pal.text_muted),
                    )
                    .tooltip(if is_folded { locale.text("tip_unfold_code") } else { locale.text("tip_fold_code") })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.collapsed_code_blocks.remove(&block_id) {
                            this.collapsed_code_blocks.insert(block_id);
                        }
                        let next_epoch = this
                            .code_fold_anim
                            .map_or(1, |(_, ep, _)| ep.wrapping_add(1));
                        this.code_fold_anim = Some((block_id, next_epoch, std::time::Instant::now()));
                        cx.notify();
                    }));
                let copy_btn = Clipboard::new(("code-copy-btn", block_id))
                    .value(code_copy.clone())
                    .tooltip(locale.text("copy"));
                // 折叠时只剩一行：语言图标 + 语言名 + 折叠了几行 + 按钮
                let folded_bar = |lang_dropdown: Popover, format_btn: Option<Button>, fold_btn: Button, copy_btn: Clipboard| {
                    h_flex()
                        .w_full()
                        .h(px(CODE_HEADER_H))
                        .items_center()
                        .justify_between()
                        .pl(px(14.))
                        .pr(px(6.))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(4.))
                                .min_w_0()
                                .child(
                                    Icon::default()
                                        .path(lang_icon)
                                        .size(px(15.))
                                        .flex_shrink_0()
                                        .text_color(pal.text_muted.opacity(0.8)),
                                )
                                .child(div().font(crate::ui::theme::mono_font()).text_color(pal.text_muted).child(lang_dropdown))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(pal.text_dimmed)
                                        .child(locale.format("code_folded_lines", "n", &line_count.to_string())),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(2.))
                                .when_some(format_btn, |d, b| d.child(b))
                                .child(fold_btn)
                                .child(copy_btn),
                        )
                };

                // 展开时不占整行标题栏：语言名淡淡地挂在右上角（点开换语言），折叠/复制按钮在悬停或
                // 光标进块时才出现；挡到第一行长代码时用代码底色垫着
                let corner = |el: AnyElement| {
                    div()
                        .when(!is_active_code, |d| d.invisible().group_hover(CODE_CARD_GROUP, |s| s.visible()))
                        .child(el)
                };

                // 一圈细边和页面区分；正在编辑时边加深一档（中性灰，不用主题蓝，和正文不抢）
                let card = v_flex()
                    .group(CODE_CARD_GROUP)
                    .w_full()
                    .min_w_0()
                    .rounded(px(CODE_RADIUS))
                    .bg(pal.code_bg)
                    .border_1()
                    .border_color(if is_active_code { pal.text_dimmed.opacity(0.45) } else { pal.code_border })
                    .when(!is_active_code, |d| d.hover(move |s| s.border_color(pal.text_dimmed.opacity(0.3))))
                    .overflow_hidden()
                    .child({
                        let fold_anim_epoch = self
                            .code_fold_anim
                            .filter(|(id, _, started)| {
                                *id == block_id
                                    && started.elapsed() < std::time::Duration::from_millis(320)
                            })
                            .map(|(_, ep, _)| ep);
                        if is_folded {
                            let bar = folded_bar(lang_dropdown, format_btn, fold_btn, copy_btn);
                            if let Some(ep) = fold_anim_epoch {
                                motion::animate_popover_dir(
                                    bar,
                                    ("code-fold-anim", ep as usize),
                                    motion::PopoverDirection::Up(5.0),
                                )
                                .into_any_element()
                            } else {
                                bar.into_any_element()
                            }
                        } else {
                            // 和第一行代码垂直居中对齐（代码上留白 14，行高 1.5 倍字号）
                            let line_h = (self.font_size() * 0.875 * 1.5).round();
                            let top = (14.0 + (line_h - CODE_CTRL_H) / 2.0).max(4.0);
                            // 底板从卡片顶边一直垫到控件下沿：gpui-base 的代码块自己也会在右上角写一个小语言名，
                            // 只靠控件本身的底色盖不全（会露出 b、h 的头），这里整块盖住
                            let controls = h_flex()
                                .absolute()
                                .top_0()
                                .right_0()
                                .pt(px(top))
                                .pb(px(2.))
                                .pl(px(4.))
                                .pr(px(10.))
                                .items_center()
                                .gap(px(1.))
                                .rounded_bl(px(8.))
                                .bg(pal.code_bg)
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                // 悬停/编辑时才出现：格式化（支持时）、折叠、复制，和语言名之间一道竖线隔开
                                .child(corner(
                                    h_flex()
                                        .items_center()
                                        .gap(px(1.))
                                        .when_some(format_btn, |d, b| d.child(b))
                                        .child(fold_btn)
                                        .child(copy_btn)
                                        .child(div().w(px(1.)).h(px(12.)).mx(px(4.)).bg(pal.text_dimmed.opacity(0.25)))
                                        .into_any_element(),
                                ))
                                .child(
                                    div()
                                        .font(crate::ui::theme::mono_font())
                                        .text_color(pal.text_dimmed)
                                        .child(lang_dropdown),
                                );
                            let body = div()
                                .relative()
                                .w_full()
                                .min_w_0()
                                .child(rendered)
                                .child(controls);
                            if let Some(ep) = fold_anim_epoch {
                                motion::animate_popover_dir(
                                    body,
                                    ("code-unfold-anim", ep as usize),
                                    motion::PopoverDirection::Down(6.0),
                                )
                                .into_any_element()
                            } else {
                                body.into_any_element()
                            }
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
}

/// 代码块右上角的语言名：原版小图标 + 淡淡的等宽小字（不带下拉箭头），悬停或打开选单时才有底色，点开换语言
struct CodeLangTrigger {
    block_id: u64,
    spec: Option<&'static lang::LangSpec>,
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
        let Self { block_id, spec, label, tip, open, dark, pal } = self;
        let icon_el = spec.map(|s| crate::workspace::overlays::slash_menu::render_lang_icon(s, 13.5, dark));
        div()
            .id(("code-lang-btn", block_id))
            .h(px(CODE_CTRL_H - 2.0))
            .px(px(7.))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded(px(6.))
            .cursor_pointer()
            .font(crate::ui::theme::mono_font())
            .text_size(px(12.5))
            .text_color(if open { pal.text_muted } else { pal.text_dimmed })
            .when(open, |d| d.bg(pal.hover_bg))
            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text_muted))
            .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip).build(window, cx))
            .when_some(icon_el, |d, ic| d.child(ic))
            .child(label)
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
        for (idx, block) in self.doc.blocks.iter().enumerate() {
            let RichBlock::CodeBlock { id, code, .. } = block else {
                continue;
            };
            if block.is_card_block() || self.collapsed_code_blocks.contains(id) {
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
