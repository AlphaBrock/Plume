//! 大纲页底部的“反向链接”：哪些文档链接到了当前文档，按文件分组，点一条跳到链接所在的地方。

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, FontWeight, HighlightStyle, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, StyledText, TestSupportExt, Window, div, px, uniform_list,
};

use crate::search::FileMatches;
use crate::storage;
use crate::ui::motion;
use crate::ui::theme::Palette;
use crate::workspace::MarkdownWorkspace;

const HEADER_H: f32 = 32.;
const ROW_H: f32 = 28.;
const LIST_PAD: f32 = 8.;
/// 展开后最多占窗口高度的这么多
const MAX_HEIGHT_RATIO: f32 = 0.35;
/// 侧栏窄，链接前面最多留这么多字，保证看得到链接本身
const LEAD_CHARS: usize = 10;

/// 把一行预览的开头截短，让第一处链接露出来
fn clip_lead(text: &str, ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let first = ranges.first().map_or(0, |r| r.start);
    let Some((cut, _)) = text[..first].char_indices().rev().nth(LEAD_CHARS).filter(|(i, _)| *i > 0) else {
        return (text.to_string(), ranges.to_vec());
    };
    let mark = '…'.len_utf8();
    (format!("…{}", &text[cut..]), ranges.iter().map(|r| r.start - cut + mark..r.end - cut + mark).collect())
}

#[derive(Clone, Copy)]
enum Row {
    File(usize),
    Line(usize, usize),
}

impl MarkdownWorkspace {
    /// 大纲下面的“反向链接 N”，没有反向链接时返回 `None`
    pub(in crate::workspace) fn render_backlinks(&self, pal: Palette, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let files = self.links.backlinks.files.clone().filter(|f| !f.is_empty())?;
        let open = self.prefs.backlinks_open;
        let count: usize = files.iter().map(|f| f.match_count()).sum();
        let list = motion::reveal_progress("backlinks-reveal", open, window, cx).map(|progress| {
            let list = self.render_backlink_rows(files, pal, window, cx);
            motion::reveal_at("backlinks-reveal", progress, list)
        });
        let header = h_flex()
            .id("backlinks-header")
            .w_full()
            .h(px(HEADER_H))
            .items_center()
            .gap(px(6.))
            .px(px(12.))
            .cursor_pointer()
            .text_size(px(12.5))
            .text_color(pal.text_muted)
            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            .on_click(cx.listener(|this, _, _, cx| {
                this.prefs.backlinks_open = !this.prefs.backlinks_open;
                storage::save_prefs(&this.prefs);
                cx.notify();
            }))
            .child(
                Icon::default()
                    .path(if open { "icons/chevron-down.svg" } else { "icons/chevron-right.svg" })
                    .size(px(13.))
                    .flex_none()
                    .text_color(pal.text_dimmed),
            )
            .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(Self::locale(cx).text("backlinks_title")))
            .child(div().flex_none().text_xs().text_color(pal.text_dimmed).child(count.to_string()))
            .test_support();
        Some(
            v_flex()
                .w_full()
                .flex_none()
                .border_t_1()
                .border_color(pal.subtle_border)
                .child(header)
                .children(list)
                .into_any_element(),
        )
    }

    fn render_backlink_rows(&self, files: Arc<Vec<FileMatches>>, pal: Palette, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let rows: Rc<Vec<Row>> = Rc::new(
            files
                .iter()
                .enumerate()
                .flat_map(|(fi, f)| std::iter::once(Row::File(fi)).chain((0..f.lines.len()).map(move |li| Row::Line(fi, li))))
                .collect(),
        );
        let row_count = rows.len();
        let weak = cx.entity().downgrade();
        let hit_style = HighlightStyle { color: Some(pal.accent), font_weight: Some(FontWeight::MEDIUM), ..Default::default() };
        let list = uniform_list("backlinks-list", row_count, move |range, _, _| {
            range
                .map(|ix| {
                    let (fi, li) = match rows[ix] {
                        Row::File(fi) => (fi, None),
                        Row::Line(fi, li) => (fi, Some(li)),
                    };
                    let file = &files[fi];
                    let hit = &file.lines[li.unwrap_or(0)];
                    let (path, line, char_col) = (file.path.clone(), hit.line, hit.char_col);
                    let weak = weak.clone();
                    let row = h_flex()
                        .id(("backlink-row", ix))
                        .w_full()
                        .h(px(ROW_H))
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.hover_bg))
                        .on_click(move |_, window, cx| {
                            let path = path.clone();
                            let _ = weak.update(cx, |this, cx| {
                                this.open_global_search_hit(path, line, char_col, window, cx);
                            });
                        });
                    if li.is_none() {
                        let name = file.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        return row
                            .child(Icon::default().path("icons/file-text.svg").size(px(13.)).flex_none().text_color(pal.text_muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text)
                                    .child(name),
                            )
                            .child(div().flex_none().text_xs().text_color(pal.text_dimmed).child(file.match_count().to_string()))
                            .test_support()
                            .into_any_element();
                    }
                    let (text, ranges) = clip_lead(&hit.preview, &hit.ranges);
                    row.pl(px(27.))
                        .child(
                            div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(pal.text_muted).child(
                                StyledText::new(SharedString::from(text)).with_highlights(ranges.into_iter().map(|r| (r, hit_style))),
                            ),
                        )
                        .test_support()
                        .into_any_element()
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.backlinks_scroll)
        .size_full()
        .px(px(8.))
        .pb(px(LIST_PAD));
        // 列表多高都不挤掉大纲，放不下就自己滚动
        let max_h = f32::from(window.viewport_size().height) * MAX_HEIGHT_RATIO;
        div()
            .w_full()
            .h(px((row_count as f32 * ROW_H + LIST_PAD).min(max_h)))
            .overflow_hidden()
            .child(list)
            .vertical_scrollbar(&self.backlinks_scroll)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lead_is_clipped_so_the_link_shows() {
        let text = "一二三四五六七八九十甲乙链接后";
        let at = text.find("链接").unwrap();
        let (out, ranges) = clip_lead(text, std::slice::from_ref(&(at..at + 6)));
        assert_eq!(out, "…二三四五六七八九十甲乙链接后");
        assert_eq!(&out[ranges[0].clone()], "链接");
        let (out, ranges) = clip_lead("短 链接", std::slice::from_ref(&(4..10)));
        assert_eq!((out.as_str(), &out[ranges[0].clone()]), ("短 链接", "链接"));
    }
}
