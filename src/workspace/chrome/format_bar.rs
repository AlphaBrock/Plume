//! WYSIWYG 编辑器居中浮动格式工具栏（`Toolbar` / `ToolbarGroup` + 段落/行内/块级/插入分组）。

use gpui_kit::{
    Anchor, AnyElement, Context, FontWeight, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, div, px,
};
use gpui_kit::component::{Icon, Sizable, h_flex};
use gpui_kit::component::toolbar::{Toolbar, ToolbarGroup};

use crate::markdown::richtext::{InlineFormat, RichBlock, RichDoc};
use crate::ui::theme::Palette;
use crate::workspace::chrome::menu::{
    floating_toolbar, menu_key, tool_cell, tool_divider, tool_icon, tool_icon_btn, tool_tip,
};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::FORMAT_BAR_HEIGHT;

impl MarkdownWorkspace {
    /// 浮动格式工具栏：相对编辑器居中、分 4 组，外观和 / 菜单同一套。
    pub(in crate::workspace) fn render_format_bar(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = Self::locale(cx);
        let cur_idx = self.current_block_index();
        let cur_block = self.doc.blocks.get(cur_idx);

        let (blk_label, blk_icon) = match cur_block {
            Some(RichBlock::Heading { level: 1, .. }) => {
                (locale.text("blk_h1"), "icons/heading-1.svg")
            }
            Some(RichBlock::Heading { level: 2, .. }) => {
                (locale.text("blk_h2"), "icons/heading-2.svg")
            }
            Some(RichBlock::Heading { level: 3, .. }) => {
                (locale.text("blk_h3"), "icons/heading-3.svg")
            }
            Some(RichBlock::Heading { level: 4, .. }) => {
                (locale.text("blk_h4"), "icons/heading-4.svg")
            }
            Some(RichBlock::Heading { level: 5, .. }) => {
                (locale.text("blk_h5"), "icons/heading-5.svg")
            }
            Some(RichBlock::Heading { .. }) => (locale.text("blk_h6"), "icons/heading-6.svg"),
            Some(RichBlock::Blockquote { .. }) => (locale.text("blk_quote"), "icons/quote.svg"),
            Some(RichBlock::BulletListItem { .. }) => (locale.text("blk_bullet"), "icons/list.svg"),
            Some(RichBlock::OrderedListItem { .. }) => {
                (locale.text("blk_ordered"), "icons/list-ordered.svg")
            }
            Some(RichBlock::TaskListItem { .. }) => {
                (locale.text("blk_task"), "icons/list-checks.svg")
            }
            _ => (locale.text("blk_paragraph"), "icons/pilcrow.svg"),
        };
        // 段落和标题用文字标记（T / H1…），和 / 菜单顶部的格子一致
        let blk_glyph: Option<gpui_kit::SharedString> = match cur_block {
            Some(RichBlock::Heading { level, .. }) => Some(format!("H{level}").into()),
            Some(RichBlock::Paragraph { .. }) | None => Some("T".into()),
            _ => None,
        };

        let is_quote = matches!(cur_block, Some(RichBlock::Blockquote { .. }));
        let is_bullet = matches!(cur_block, Some(RichBlock::BulletListItem { .. }));
        let is_ordered = matches!(cur_block, Some(RichBlock::OrderedListItem { .. }));
        let is_task = matches!(cur_block, Some(RichBlock::TaskListItem { .. }));

        // 检测当前选区或光标所在词的行内格式状态，同步高亮对应 Toggle 按钮
        let (is_bold, is_italic, is_strike, is_code) = self
            .cursor_leaf
            .and_then(|addr| {
                let rt = self.doc.leaf_rich_text(addr)?;
                let sel = self.selected_byte_range();
                let probe = if !sel.is_empty() {
                    sel
                } else {
                    rt.word_range_at(self.cursor_head.index)
                };
                (!probe.is_empty()).then(|| {
                    (
                        rt.has_format(probe.clone(), InlineFormat::Bold),
                        rt.has_format(probe.clone(), InlineFormat::Italic),
                        rt.has_format(probe.clone(), InlineFormat::Strikethrough),
                        rt.has_format(probe, InlineFormat::Code),
                    )
                })
            })
            .unwrap_or_default();

        // 外观和 / 菜单一致：同一块浮层底板，按钮用菜单顶部图标格的样式（见 menu::tool_cell）
        let open_menu = self.app_menu_key();
        let fmt_btn = |id: &'static str, icon: &'static str, active: bool, tip: &'static str| {
            tool_icon_btn(id, pal, active, icon, tip)
        };
        // 带下拉的按钮：图标后面跟一个小箭头，菜单开着时保持按下状态
        let drop_btn = |id: &'static str, key: u64, icon: &'static str, tip: &'static str| {
            tool_tip(
                tool_cell(id, pal, open_menu == Some(key))
                    .gap(px(2.))
                    .px(px(6.))
                    .child(tool_icon(icon))
                    .child(Icon::default().path("icons/chevron-down.svg").size(px(12.)).text_color(pal.text_dimmed)),
                tip,
            )
        };

        let block_key = menu_key("fmt-block-type", 0);
        let block_glyph: AnyElement = match blk_glyph {
            Some(text) => div()
                .flex_none()
                .min_w(px(16.))
                .text_center()
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.text_muted)
                .child(text)
                .into_any_element(),
            None => tool_icon(blk_icon).text_color(pal.text_muted).into_any_element(),
        };
        let block_type_btn = tool_tip(
            tool_cell("fmt-block-type", pal, open_menu == Some(block_key))
                .gap(px(6.))
                .px(px(8.))
                .text_color(pal.text)
                .child(block_glyph)
                .child(div().child(blk_label))
                .child(Icon::default().path("icons/chevron-down.svg").size(px(14.)).text_color(pal.text_dimmed)),
            locale.text("tip_block_type"),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            let entries = this.block_type_menu(cx);
            this.toggle_trigger_menu(block_key, Anchor::TopLeft, entries, cx);
        }));
        let block_type_btn = self.menu_trigger(block_key, block_type_btn);

        let alert_key = menu_key("fmt-alert-menu", 0);
        let alert_menu_btn = drop_btn("fmt-alert-menu", alert_key, "icons/lightbulb.svg", locale.text("tip_alert"))
            .on_click(cx.listener(move |this, _, _, cx| {
                let entries = this.toolbar_alert_menu(cx);
                this.toggle_trigger_menu(alert_key, Anchor::TopLeft, entries, cx);
            }));
        let alert_menu_btn = self.menu_trigger(alert_key, alert_menu_btn);

        let image_key = menu_key("fmt-image-menu", 0);
        let image_menu_btn = drop_btn("fmt-image-menu", image_key, "icons/image.svg", locale.text("tip_image"))
            .on_click(cx.listener(move |this, _, _, cx| {
                let entries = this.toolbar_media_menu(cx);
                this.toggle_trigger_menu(image_key, Anchor::TopLeft, entries, cx);
            }));
        let image_menu_btn = self.menu_trigger(image_key, image_menu_btn);

        let inline_toggle =
            |id: &'static str, icon: &'static str, active: bool, tip: &'static str, fmt: InlineFormat, cx: &mut Context<Self>| {
                fmt_btn(id, icon, active, tip).on_click(cx.listener(move |this, _, window, cx| {
                    this.apply_inline_format(fmt, window, cx);
                }))
            };
        let block_toggle = |id: &'static str,
                            icon: &'static str,
                            active: bool,
                            tip: &'static str,
                            f: fn(&mut RichDoc, usize),
                            cx: &mut Context<Self>| {
            fmt_btn(id, icon, active, tip).on_click(cx.listener(move |this, _, window, cx| {
                let idx = this.current_block_index();
                f(&mut this.doc, idx);
                window.focus(&this.focus_handle, cx);
                cx.notify();
            }))
        };

        // 与表格栏、选区条、图片属性条共用同一套工具条底板，并以原生 Toolbar / ToolbarGroup 组织分组语义
        let toolbar_pill = floating_toolbar(cx, true).child(
            Toolbar::new("editor-format-toolbar")
                .small()
                .p_0()
                .min_h(px(30.))
                .gap(px(2.))
                // 组 1：段落 / 标题层级
                .content(
                    ToolbarGroup::new("fmt-group-block")
                        .gap(px(2.))
                        .content(block_type_btn),
                )
                .content(tool_divider(pal))
                // 组 2：行内格式
                .content(
                    ToolbarGroup::new("fmt-group-inline")
                        .gap(px(2.))
                        .content(inline_toggle(
                            "fmt-bold",
                            "icons/bold.svg",
                            is_bold,
                            locale.text("tip_bold"),
                            InlineFormat::Bold,
                            cx,
                        ))
                        .content(inline_toggle(
                            "fmt-italic",
                            "icons/italic.svg",
                            is_italic,
                            locale.text("tip_italic"),
                            InlineFormat::Italic,
                            cx,
                        ))
                        .content(inline_toggle(
                            "fmt-strike",
                            "icons/strikethrough.svg",
                            is_strike,
                            locale.text("tip_strike"),
                            InlineFormat::Strikethrough,
                            cx,
                        ))
                        .content(inline_toggle(
                            "fmt-code",
                            "icons/code.svg",
                            is_code,
                            locale.text("tip_code"),
                            InlineFormat::Code,
                            cx,
                        ))
                        .content(
                            fmt_btn("fmt-link", "icons/link.svg", false, locale.text("tip_link"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_link_dialog(window, cx)
                                })),
                        ),
                )
                .content(tool_divider(pal))
                // 组 3：块级结构
                .content(
                    ToolbarGroup::new("fmt-group-structure")
                        .gap(px(2.))
                        .content(block_toggle(
                            "fmt-quote",
                            "icons/quote.svg",
                            is_quote,
                            locale.text("tip_quote"),
                            |d, i| d.toggle_blockquote(i),
                            cx,
                        ))
                        .content(block_toggle(
                            "fmt-list",
                            "icons/list.svg",
                            is_bullet,
                            locale.text("tip_list"),
                            |d, i| d.toggle_bullet_list(i),
                            cx,
                        ))
                        .content(block_toggle(
                            "fmt-ordered-list",
                            "icons/list-ordered.svg",
                            is_ordered,
                            locale.text("tip_ordered_list"),
                            |d, i| d.toggle_ordered_list(i),
                            cx,
                        ))
                        .content(block_toggle(
                            "fmt-task",
                            "icons/list-checks.svg",
                            is_task,
                            locale.text("tip_task"),
                            |d, i| d.toggle_task_list(i),
                            cx,
                        )),
                )
                .content(tool_divider(pal))
                // 组 4：插入块元素
                .content(
                    ToolbarGroup::new("fmt-group-insert")
                        .gap(px(2.))
                        .content(alert_menu_btn)
                        .content(
                            fmt_btn(
                                "fmt-codeblock",
                                "icons/square-code.svg",
                                false,
                                locale.text("tip_code_block"),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.insert_code_block(window, cx)
                            })),
                        )
                        .content(
                            fmt_btn("fmt-table", "icons/table.svg", false, locale.text("tip_table"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_table_dialog(window, cx)
                                })),
                        )
                        .content(image_menu_btn)
                        .content(
                            fmt_btn(
                                "fmt-mermaid",
                                "icons/git-branch.svg",
                                false,
                                locale.text("tip_mermaid"),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.insert_mermaid(window, cx)
                            })),
                        )
                        .content(
                            fmt_btn(
                                "fmt-divider",
                                "icons/separator-horizontal.svg",
                                false,
                                locale.text("tip_divider"),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.insert_divider(window, cx)
                            })),
                        ),
                ),
        );

        h_flex()
            .w_full()
            .h(px(FORMAT_BAR_HEIGHT))
            .items_center()
            .justify_center()
            .px(px(16.))
            .pt(px(6.))
            .pb(px(6.))
            .child(toolbar_pill)
    }
}
