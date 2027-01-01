//! 文字排版：文字元素按原样分行，形状和便签里的文字自动换行并居中，画框名称写在框的上方。
//! 画面、光标、导出 SVG 和保存文件都用这里算出来的位置。

use std::ops::Range;

use crate::whiteboard::core::model::{Align, Color, Element, FRAME_LABEL_HEIGHT, FRAME_LABEL_SIZE, Font, Form, Kind, Rect, Vec2, vec2};

/// 返回文字在给定字号和字体下的宽和高（画布单位）。
pub type Measure = fn(&str, f32, Font) -> (f32, f32);

/// 文字离形状边缘的距离
pub const PADDING: f32 = 10.;
/// 菱形和椭圆里能放文字的宽度占外接框的比例
const INSCRIBED_RATIO: f32 = 0.7;
/// 从这里开始的字符（中日韩文字和全角标点）前后都可以换行
const WIDE_CHARACTERS: char = '\u{2e80}';
/// 连线上的文字和线之间空出来的距离
pub const LABEL_GAP: f32 = 4.;
/// 便签和评论上日期的字号
pub const DATE_SIZE: f32 = 12.;
/// 便签的日期离右边和底边的距离
const DATE_MARGIN: f32 = 10.;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// 这一行在元素文字里的字节范围，不含换行符
    pub range: Range<usize>,
    /// 这一行左上角相对元素 x、y 的位置
    pub origin: Vec2,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextLayout {
    /// 至少有一行，没有文字时是一个空行，光标画在那里
    pub lines: Vec<Line>,
    pub line_height: f32,
    pub font_size: f32,
    pub font: Font,
    pub color: Color,
}

impl TextLayout {
    pub fn height(&self) -> f32 {
        self.lines.len() as f32 * self.line_height
    }
}

/// 把一段没有换行符的文字按宽度折成几行，返回每行的字节范围。
/// 优先在空格和中文字符之间断开，一个词比整行还宽时从中间断。
fn wrap_line(text: &str, offset: usize, limit: f32, width: &impl Fn(&str) -> f32, lines: &mut Vec<Range<usize>>) {
    let mut start = 0;
    while start < text.len() {
        if width(&text[start..]) <= limit {
            break;
        }
        let mut fit = start;
        let mut last_break = None;
        let mut previous = ' ';
        for (index, character) in text[start..].char_indices() {
            let index = start + index;
            let end = index + character.len_utf8();
            let breakable = index > start && (previous == ' ' || character >= WIDE_CHARACTERS || previous >= WIDE_CHARACTERS);
            if breakable {
                last_break = Some(index);
            }
            if width(text[start..end].trim_end()) > limit {
                break;
            }
            fit = end;
            previous = character;
        }
        // 第一个字就放不下时也要前进，否则会一直循环
        let first = start + text[start..].chars().next().map_or(1, char::len_utf8);
        let end = match last_break {
            Some(index) if fit < text.len() => index,
            _ => fit,
        }
        .max(first);
        lines.push(offset + start..offset + end);
        start = end;
    }
    if start < text.len() || start == 0 {
        lines.push(offset + start..offset + text.len());
    }
}

pub fn wrap(text: &str, limit: f32, width: impl Fn(&str) -> f32) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut offset = 0;
    for line in text.split('\n') {
        wrap_line(line, offset, limit, &width, &mut lines);
        offset += line.len() + 1;
    }
    lines
}

/// 形状里一行文字最宽能有多宽。
fn inner_width(element: &Element) -> f32 {
    let width = match element.kind {
        Kind::Diamond | Kind::Ellipse => element.width * INSCRIBED_RATIO,
        // 斜边占掉一些
        _ if matches!(element.form(), Some(Form::Hexagon | Form::Slanted)) => element.width - PADDING * 2. - element.form_inset(),
        _ => element.width - PADDING * 2.,
    };
    width.max(1.)
}

/// 形状里文字最高能有多高，上下已经留了边。
fn inner_height(element: &Element) -> f32 {
    let ratio = if matches!(element.kind, Kind::Diamond | Kind::Ellipse) { INSCRIBED_RATIO } else { 1. };
    element.height * ratio - PADDING * 2. - cap_height(element)
}

/// 圆柱顶上的盖子占的高度，字写在盖子下面
fn cap_height(element: &Element) -> f32 {
    if element.form() == Some(Form::Cylinder) { element.form_inset() * 2. } else { 0. }
}

pub fn layout(element: &Element, measure: Measure) -> TextLayout {
    let text = element.text.as_str();
    let (font_size, font, color) = match element.kind {
        // 画框的名称是标签，不是画布上的内容，用界面字体
        Kind::Frame => (FRAME_LABEL_SIZE, Font::Normal, element.frame_label_color()),
        _ => (element.style.font_size, element.style.font, element.text_color.unwrap_or(element.style.stroke)),
    };
    let line_height = measure("Ag", font_size, font).1;
    let width = |part: &str| measure(part, font_size, font).0;
    let hard_lines = || {
        let mut offset = 0;
        text.split('\n')
            .map(|line| {
                let range = offset..offset + line.len();
                offset += line.len() + 1;
                range
            })
            .collect::<Vec<_>>()
    };
    let lines = match element.kind {
        Kind::Frame => {
            let gap = (FRAME_LABEL_HEIGHT - line_height) / 2.;
            let origin = vec2(0., -FRAME_LABEL_HEIGHT + gap);
            vec![Line { range: 0..text.len(), origin }]
        }
        // 连线上的文字：每行居中，整段的中心在线上
        kind if kind.is_linear() => {
            let center = element.label_center();
            let ranges = hard_lines();
            let top = center.y - ranges.len() as f32 * line_height / 2.;
            ranges
                .into_iter()
                .enumerate()
                .map(|(index, range)| {
                    let line_width = width(&text[range.clone()]);
                    Line { range, origin: vec2(center.x - line_width / 2., top + index as f32 * line_height) }
                })
                .collect()
        }
        kind if kind.is_container() => {
            let room = inner_width(element);
            let ranges = wrap(text, room, width);
            let height = ranges.len() as f32 * line_height;
            let align = element.style.align_in(kind);
            let vertical = element.style.vertical_align.unwrap_or(Align::Center);
            // 放不下时不管靠哪边都居中，不往外冒
            let top = (element.height + cap_height(element) - height) / 2. + vertical.shift((inner_height(element) - height).max(0.));
            ranges
                .into_iter()
                .enumerate()
                .map(|(index, range)| {
                    let line_width = width(text[range.clone()].trim_end());
                    let left = (element.width - line_width) / 2. + align.shift((room - line_width).max(0.));
                    Line { range, origin: vec2(left, top + index as f32 * line_height) }
                })
                .collect()
        }
        _ => hard_lines()
            .into_iter()
            .enumerate()
            .map(|(index, range)| {
                let left = match element.style.align_in(element.kind) {
                    Align::Start => 0.,
                    align => {
                        let room = element.width - width(&text[range.clone()]);
                        room / 2. + align.shift(room)
                    }
                };
                Line { range, origin: vec2(left, index as f32 * line_height) }
            })
            .collect(),
    };
    TextLayout {
        lines,
        line_height,
        font_size,
        font,
        color,
    }
}

/// 连线上的文字占的地方（画布坐标，元素没转时），外面留一圈 LABEL_GAP，线在这里断开。
/// 没写字时是中心处一行高的一小块，编辑时点在那里也算点在文字上。
pub fn label_box(element: &Element, layout: &TextLayout, measure: Measure) -> Rect {
    let origin = vec2(element.x, element.y);
    let mut area: Option<Rect> = None;
    for line in &layout.lines {
        let width = measure(element.text[line.range.clone()].trim_end(), layout.font_size, layout.font).0;
        let corner = origin + line.origin;
        let piece = Rect { x: corner.x, y: corner.y, w: width, h: layout.line_height };
        area = Some(area.map_or(piece, |area| area.union(piece)));
    }
    let center = origin + element.label_center();
    let area = area.unwrap_or(Rect { x: center.x, y: center.y - layout.line_height / 2., w: 0., h: layout.line_height });
    area.expanded(LABEL_GAP)
}

/// 文字 range 盖住的地方：每行一块，四个角是画布坐标，元素转了跟着转。
/// newline 为真时选区跨过的换行符也画一小块，空行被选中时看得出来。
pub fn range_quads(element: &Element, layout: &TextLayout, range: &Range<usize>, newline: bool, measure: Measure) -> Vec<[Vec2; 4]> {
    let text = element.text.as_str();
    let width = |part: &str| measure(part, layout.font_size, layout.font).0;
    let center = element.center();
    let mut quads = Vec::new();
    for line in &layout.lines {
        let (start, end) = (range.start.max(line.range.start), range.end.min(line.range.end));
        let breaks = newline && range.start <= line.range.end && range.end > line.range.end && text[line.range.end..].starts_with('\n');
        if start > end || (start == end && !breaks) {
            continue;
        }
        let extra = if breaks { layout.font_size * 0.3 } else { 0. };
        let left = vec2(element.x + line.origin.x + width(&text[line.range.start..start]), element.y + line.origin.y);
        let size = vec2(width(&text[start..end]) + extra, layout.line_height);
        let corners = [left, left + vec2(size.x, 0.), left + size, left + vec2(0., size.y)];
        quads.push(corners.map(|corner| corner.rotated_around(center, element.angle)));
    }
    quads
}

/// 光标画在第几行。自动换行处的光标平时算下一行开头，wrap_end 时算上一行末尾。
pub fn caret_line(layout: &TextLayout, cursor: usize, wrap_end: bool) -> usize {
    let lines = &layout.lines;
    if wrap_end {
        let ends_here = lines.iter().position(|line| line.range.end == cursor && line.range.start < cursor);
        if let Some(index) = ends_here.filter(|index| lines.get(index + 1).is_some_and(|next| next.range.start == cursor)) {
            return index;
        }
    }
    lines.iter().rposition(|line| line.range.start <= cursor).unwrap_or(0)
}

/// 第 index 行里离横坐标 x（相对元素）最近的字符边界，以及它是不是停在自动换行的行尾。
pub fn offset_on_line(element: &Element, layout: &TextLayout, index: usize, x: f32, measure: Measure) -> (usize, bool) {
    let text = element.text.as_str();
    let line = &layout.lines[index.min(layout.lines.len() - 1)];
    let x = x - line.origin.x;
    let mut best = line.range.start;
    let mut previous = 0.;
    for (offset, character) in text[line.range.clone()].char_indices() {
        let end = line.range.start + offset + character.len_utf8();
        let width = measure(&text[line.range.start..end], layout.font_size, layout.font).0;
        // 点在这个字左半边时停在它前面
        if x < (previous + width) / 2. {
            return (best, false);
        }
        best = end;
        previous = width;
    }
    let wrapped = layout.lines.get(index + 1).is_some_and(|next| next.range.start == line.range.end);
    if wrapped && best > line.range.start {
        // 在空格处换的行，行尾的空格看不见，停在它前面
        let last = text[line.range.clone()].chars().next_back();
        if last.is_some_and(char::is_whitespace) {
            return (best - last.map_or(0, char::len_utf8), false);
        }
        return (best, true);
    }
    (best, false)
}

/// 点在 local（元素没转时的画布坐标）处对应的字符边界：先按纵坐标找行，再按横坐标找字。
pub fn offset_at(element: &Element, layout: &TextLayout, local: Vec2, measure: Measure) -> (usize, bool) {
    let relative = local - vec2(element.x, element.y);
    let index = layout.lines.iter().rposition(|line| line.origin.y <= relative.y).unwrap_or(0);
    offset_on_line(element, layout, index, relative.x, measure)
}

/// 日期写在哪里（相对元素的 x、y）：便签在右下角，评论在卡片里文字的下面。
/// 没有日期或者放不下时返回 None。
pub fn date_origin(element: &Element, measure: Measure) -> Option<Vec2> {
    if element.date.is_empty() {
        return None;
    }
    let (width, height) = measure(&element.date, DATE_SIZE, element.style.font);
    match element.kind {
        Kind::Sticky => {
            let left = element.width - DATE_MARGIN - width;
            (left >= DATE_MARGIN).then(|| vec2(left, element.height - DATE_MARGIN - height))
        }
        _ => None,
    }
}

/// 形状要多高才放得下里面的文字。
pub fn needed_height(element: &Element, measure: Measure) -> f32 {
    let layout = layout(element, measure);
    let ratio = match element.kind {
        Kind::Diamond | Kind::Ellipse => 1. / INSCRIBED_RATIO,
        _ => 1.,
    };
    // 圆柱的盖子随高度变，按它最高占多少留
    let lid = if element.form() == Some(Form::Cylinder) { (element.width * 0.1).min(layout.height() * 0.3) * 2. } else { 0. };
    (layout.height() + PADDING * 2.) * ratio + lid
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::whiteboard::core::model::tests::element;

    /// 每个字符宽半个字号，行高 1.25 倍字号。
    pub fn measure(text: &str, size: f32, _: Font) -> (f32, f32) {
        let widest = text.split('\n').map(|line| line.chars().count()).max().unwrap_or(0);
        (widest as f32 * size / 2., text.split('\n').count() as f32 * size * 1.25)
    }

    fn pieces(text: &str, limit: f32) -> Vec<&str> {
        wrap(text, limit, |part| part.chars().count() as f32)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn wraps_at_spaces_and_keeps_hard_breaks() {
        assert_eq!(pieces("one two three", 7.), ["one two ", "three"]);
        assert_eq!(pieces("ab\n\ncd", 10.), ["ab", "", "cd"]);
        assert_eq!(pieces("", 10.), [""]);
    }

    #[test]
    fn chinese_breaks_anywhere_and_long_words_are_split() {
        assert_eq!(pieces("今天天气不错", 4.), ["今天天气", "不错"]);
        assert_eq!(pieces("abcdefgh", 3.), ["abc", "def", "gh"]);
        // 一个字都放不下时每行一个字，不会死循环
        assert_eq!(pieces("abc", 0.5), ["a", "b", "c"]);
    }

    #[test]
    fn ranges_cover_the_text_without_gaps() {
        let text = "hello wide world\n第二行 mixed 内容";
        let ranges = wrap(text, 6., |part| part.chars().count() as f32);
        let mut expected = 0;
        for range in &ranges {
            // 只有换行符会被跳过
            assert!(range.start == expected || (range.start == expected + 1 && text.as_bytes()[expected] == b'\n'));
            expected = range.end;
        }
        assert_eq!(expected, text.len());
    }

    #[test]
    fn text_elements_keep_their_lines() {
        let mut text = element(Kind::Text, 0., 0., 100., 50.);
        text.text = "ab\ncde".into();
        let layout = layout(&text, measure);
        assert_eq!(layout.lines.len(), 2);
        assert_eq!(layout.lines[1].range, 3..6);
        assert_eq!(layout.lines[1].origin, vec2(0., 25.));
        assert_eq!(caret_line(&layout, 2, false), 0);
        assert_eq!(caret_line(&layout, 3, false), 1);
    }

    #[test]
    fn clicks_land_on_the_nearest_character_boundary() {
        let mut note = element(Kind::Sticky, 0., 0., 100., 100.);
        note.style.font_size = 20.;
        note.text = "abcd efgh ijkl".into();
        let layout = layout(&note, measure);
        // 第一行从 x=30 开始，每个字宽 10；点在 b 的左半边停在 b 前面
        assert_eq!(offset_at(&note, &layout, vec2(44., 15.), measure), (1, false));
        assert_eq!(offset_at(&note, &layout, vec2(46., 15.), measure), (2, false));
        // 点在第一行行尾外面：换行处的空格看不见，停在空格前面
        assert_eq!(offset_at(&note, &layout, vec2(95., 15.), measure), (4, false));
        // 点在第一行上面算第一行，点在最后一行下面算最后一行的末尾
        assert_eq!(offset_at(&note, &layout, vec2(0., -50.), measure), (0, false));
        assert_eq!(offset_at(&note, &layout, vec2(99., 99.), measure), (14, false));
    }

    #[test]
    fn caret_at_a_wrap_without_a_space_stays_on_the_line_that_was_clicked() {
        let mut note = element(Kind::Sticky, 0., 0., 100., 100.);
        note.style.font_size = 20.;
        note.text = "中文字中文字中文字中".into();
        let layout = layout(&note, measure);
        let first = layout.lines[0].range.clone();
        assert_eq!(first, 0..24);
        let y = layout.lines[0].origin.y + 5.;
        assert_eq!(offset_at(&note, &layout, vec2(99., y), measure), (24, true));
        assert_eq!(caret_line(&layout, 24, true), 0);
        assert_eq!(caret_line(&layout, 24, false), 1);
    }

    #[test]
    fn selection_quads_cover_each_line_and_selected_line_breaks() {
        let mut note = element(Kind::Sticky, 0., 0., 100., 100.);
        note.style.font_size = 20.;
        note.text = "abcd efgh ijkl".into();
        let wrapped = layout(&note, measure);
        let quads = range_quads(&note, &wrapped, &(1..7), true, measure);
        assert_eq!(quads.len(), 2);
        assert_eq!((quads[0][0], quads[0][2]), (vec2(40., 12.5), vec2(80., 37.5)));
        assert_eq!((quads[1][0], quads[1][2]), (vec2(30., 37.5), vec2(50., 62.5)));

        let mut text = element(Kind::Text, 0., 0., 100., 75.);
        text.text = "ab\n\ncd".into();
        let lines = layout(&text, measure);
        let quads = range_quads(&text, &lines, &(0..6), true, measure);
        // 空的第二行也有一小块
        assert_eq!(quads.len(), 3);
        assert!(quads[1][1].x > quads[1][0].x);
        assert_eq!(range_quads(&text, &lines, &(0..6), false, measure).len(), 2);
    }

    #[test]
    fn container_text_is_wrapped_and_centered() {
        let mut note = element(Kind::Sticky, 0., 0., 100., 100.);
        note.style.font_size = 20.;
        note.text = "abcd efgh ijkl".into();
        let layout = layout(&note, measure);
        // 每个字符宽 10，可用宽度 80
        let lines: Vec<&str> = layout.lines.iter().map(|line| &note.text[line.range.clone()]).collect();
        assert_eq!(lines, ["abcd ", "efgh ", "ijkl"]);
        assert_eq!(layout.lines[0].origin, vec2(30., 12.5));
        assert_eq!(layout.lines[2].origin.y, 62.5);
        assert_eq!(needed_height(&note, measure), 95.);
    }

    #[test]
    fn empty_container_has_one_centered_line() {
        let note = element(Kind::Rectangle, 0., 0., 100., 60.);
        let layout = layout(&note, measure);
        assert_eq!(layout.lines.len(), 1);
        assert_eq!(layout.lines[0].origin, vec2(50., 17.5));
    }

    #[test]
    fn frame_name_sits_above_the_frame() {
        let mut frame = element(Kind::Frame, 0., 0., 200., 100.);
        frame.text = "流程".into();
        let layout = layout(&frame, measure);
        assert_eq!(layout.font_size, FRAME_LABEL_SIZE);
        assert!(layout.lines[0].origin.y < 0. && layout.lines[0].origin.y >= -FRAME_LABEL_HEIGHT);
        // 名称是标签，不管画框的样式里是什么字体
        assert_eq!(layout.font, Font::Normal);
    }

    #[test]
    fn text_leans_to_the_side_it_is_aligned_to() {
        let mut text = element(Kind::Text, 0., 0., 60., 50.);
        text.text = "ab\nabcdef".into();
        text.style.align = Some(Align::End);
        let left = |element: &Element| super::layout(element, measure).lines[0].origin;
        assert_eq!(left(&text), vec2(40., 0.));
        text.style.align = Some(Align::Center);
        assert_eq!(left(&text), vec2(20., 0.));

        let mut shape = element(Kind::Rectangle, 0., 0., 200., 100.);
        shape.text = "ab".into();
        assert_eq!(left(&shape), vec2(90., 37.5));
        (shape.style.align, shape.style.vertical_align) = (Some(Align::Start), Some(Align::End));
        assert_eq!(left(&shape), vec2(PADDING, 100. - PADDING - 25.));
        // 放不下时居中，不往外冒
        shape.height = 20.;
        assert_eq!(left(&shape).y, -2.5);
    }

    #[test]
    fn sticky_date_sits_in_the_bottom_right() {
        let mut note = element(Kind::Sticky, 0., 0., 200., 200.);
        assert_eq!(date_origin(&note, measure), None);
        note.date = "2026-11-11".into();
        // 10 个字符宽 60，行高 15
        assert_eq!(date_origin(&note, measure), Some(vec2(200. - 10. - 60., 200. - 10. - 15.)));
        note.width = 75.;
        assert_eq!(date_origin(&note, measure), None);
    }
}
