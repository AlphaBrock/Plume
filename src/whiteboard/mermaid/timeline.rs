//! Mermaid 时间线：自己解析、自己排，转成能编辑的图形。
//!
//! 布局库会丢掉单独一行写的事件（`: 另一件事`），也不记时期属于哪个分组，所以自己来。
//! 横排（默认）：分组的标题在最上面，横跨它的几个时期；下面一排时期，再下面一根带箭头的轴，
//! 每个时期的事件在轴下面往下摞，一根虚线从时期连下来。竖排（timeline TD）把横竖换过来。
//! 一个时期、它的事件、轴上的点和虚线编成一组，拖着一起走。
//! 配色参考 mermaid-to-excalidraw（MIT）：每个分组（没有分组时每个时期）一套 Excalidraw 调色板里的颜色。

use crate::whiteboard::core::layout::{self, Measure};
use crate::whiteboard::core::model::{ArrowKind, Color, Element, FillStyle, Head, Kind, Rect, StrokeStyle, Style, vec2};

const TITLE_SIZE: f32 = 20.;
const TEXT_SIZE: f32 = 14.;
/// 每个框多宽（字多了换行），最矮多高
const BOX_WIDTH: f32 = 160.;
const BOX_MIN_HEIGHT: f32 = 44.;
/// 框和框之间、一排和一排之间、事件和事件之间的空
const COLUMN_GAP: f32 = 20.;
const ROW_GAP: f32 = 16.;
const EVENT_GAP: f32 = 10.;
/// 时期离轴多远，轴伸出去多长，轴上的点多大
const AXIS_GAP: f32 = 28.;
const AXIS_OVERHANG: f32 = 24.;
const DOT: f32 = 12.;
const STROKE_WIDTH: f32 = 2.;
/// 自定义颜色画事件框时，在白底上淡成多少
const EVENT_TINT: f32 = 0.16;
const CONNECTOR: Color = Color(0x86, 0x8e, 0x96);

/// 一套颜色：分组标题、时期、事件的底色，描边，字。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Colors {
    section: Color,
    period: Color,
    event: Color,
    stroke: Color,
    text: Option<Color>,
}

const fn shades(section: Color, period: Color, event: Color, stroke: Color) -> Colors {
    Colors { section, period, event, stroke, text: None }
}

/// 蓝、橙、绿、红、青、黄、紫、棕，Excalidraw 调色板里的深浅
const SERIES: [Colors; 8] = [
    shades(Color(0x4d, 0xab, 0xf7), Color(0xa5, 0xd8, 0xff), Color(0xe7, 0xf5, 0xff), Color(0x19, 0x71, 0xc2)),
    shades(Color(0xff, 0xa9, 0x4d), Color(0xff, 0xd8, 0xa8), Color(0xff, 0xf4, 0xe6), Color(0xe8, 0x59, 0x0c)),
    shades(Color(0x69, 0xdb, 0x7c), Color(0xb2, 0xf2, 0xbb), Color(0xeb, 0xfb, 0xee), Color(0x2f, 0x9e, 0x44)),
    shades(Color(0xff, 0x87, 0x87), Color(0xff, 0xc9, 0xc9), Color(0xff, 0xf5, 0xf5), Color(0xe0, 0x31, 0x31)),
    shades(Color(0x38, 0xd9, 0xa9), Color(0x96, 0xf2, 0xd7), Color(0xe6, 0xfc, 0xf5), Color(0x09, 0x92, 0x68)),
    shades(Color(0xff, 0xd4, 0x3b), Color(0xff, 0xec, 0x99), Color(0xff, 0xf9, 0xdb), Color(0xf0, 0x8c, 0x00)),
    shades(Color(0xda, 0x77, 0xf2), Color(0xee, 0xbe, 0xfa), Color(0xf8, 0xf0, 0xfc), Color(0x9c, 0x36, 0xb5)),
    shades(Color(0xd2, 0xba, 0xb0), Color(0xea, 0xdd, 0xd7), Color(0xf8, 0xf1, 0xee), Color(0x84, 0x63, 0x58)),
];
/// 第一个分组之前的时期
const MUTED: Colors = shades(Color(0xce, 0xd4, 0xda), Color(0xe9, 0xec, 0xef), Color(0xf8, 0xf9, 0xfa), Color(0x86, 0x8e, 0x96));

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Period {
    pub label: String,
    pub events: Vec<String>,
    pub section: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Timeline {
    pub title: String,
    pub sections: Vec<String>,
    pub periods: Vec<Period>,
    /// timeline TD：竖着排
    pub vertical: bool,
    /// 主题里写的 cScale0、cScale1……
    pub palette: Vec<(usize, Color)>,
    /// disableMulticolor：都用第一套颜色
    pub single: bool,
}

/// 第一行有内容的是不是 timeline（前面可以有 front matter、%%{init}%% 和 %% 注释）。
pub fn is_timeline(source: &str) -> bool {
    content(&super::split_config(source).0).into_iter().next().is_some_and(|line| line == "timeline" || line.starts_with("timeline "))
}

/// 正文里有内容的行（去掉空行和 %% 注释）。
fn content(body: &str) -> Vec<&str> {
    body.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with("%%")).collect()
}

fn clean(text: &str) -> String {
    let mut text = text.trim().to_string();
    for tag in ["<br/>", "<br />", "<BR>", "<br>"] {
        text = text.replace(tag, "\n");
    }
    text.lines().map(str::trim).collect::<Vec<_>>().join("\n")
}

/// 主题里的 cScaleN：front matter 和 %%{init}%% 两种写法都在这里找。
fn palette(source: &str) -> Vec<(usize, Color)> {
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find("cScale") {
        rest = &rest[at + "cScale".len()..];
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        let Ok(index) = rest[..digits].parse::<usize>() else {
            continue;
        };
        let after = rest[digits..].trim_start_matches(['"', '\'']).trim_start();
        let Some(value) = after.strip_prefix(':') else {
            continue;
        };
        let value = value.trim_start().trim_start_matches(['"', '\'']);
        let end = value.find(['"', '\'', ',', '}', '\n', '\r']).unwrap_or(value.len());
        if let Some(color) = super::sequence::color(value[..end].trim()) {
            found.push((index, color));
        }
    }
    found
}

pub fn parse(source: &str) -> Timeline {
    let (body, config) = super::split_config(source);
    let mut timeline = Timeline {
        palette: palette(&config),
        single: config.split("disableMulticolor").nth(1).is_some_and(|rest| rest.trim_start_matches(['"', '\'', ':', ' ']).starts_with("true")),
        ..Timeline::default()
    };
    let mut section = None;
    for line in content(&body) {
        let lower = line.to_ascii_lowercase();
        if lower == "timeline" || lower.starts_with("timeline ") {
            timeline.vertical = lower.split_whitespace().nth(1).is_some_and(|direction| matches!(direction, "td" | "tb"));
        } else if lower.starts_with("title ") {
            timeline.title = clean(&line[5..]);
        } else if lower.starts_with("section ") {
            timeline.sections.push(clean(&line[7..]));
            section = Some(timeline.sections.len() - 1);
        } else if lower.starts_with("acctitle") || lower.starts_with("accdescr") {
        } else if let Some(more) = line.strip_prefix(':') {
            // 单独一行写的事件，接在上一个时期后面
            if let Some(period) = timeline.periods.last_mut() {
                period.events.extend(more.split(':').map(clean).filter(|event| !event.is_empty()));
            }
        } else {
            let mut parts = line.split(':');
            let label = clean(parts.next().unwrap_or(""));
            let events = parts.map(clean).filter(|event| !event.is_empty()).collect();
            timeline.periods.push(Period { label, events, section });
        }
    }
    timeline
}

/// 自定义颜色在白底上淡一些，当事件框的底色。
fn tint(color: Color, opacity: f32) -> Color {
    let mix = |channel: u8| (255. - (255. - f32::from(channel)) * opacity).round() as u8;
    Color(mix(color.0), mix(color.1), mix(color.2))
}

/// 深的底色上写白字。
fn ink_on(fill: Color) -> Option<Color> {
    let luminance = (0.299 * f32::from(fill.0) + 0.587 * f32::from(fill.1) + 0.114 * f32::from(fill.2)) / 255.;
    (luminance < 0.5).then_some(Color::WHITE)
}

/// 第 index 套颜色：主题里写了 cScale 就用它，否则用调色板里的。
fn colors_of(timeline: &Timeline, index: usize) -> Colors {
    let index = if timeline.single { 0 } else { index };
    match timeline.palette.iter().find(|(number, _)| *number == index) {
        Some((_, fill)) => Colors { section: *fill, period: *fill, event: tint(*fill, EVENT_TINT), stroke: *fill, text: ink_on(*fill) },
        None => SERIES[index % SERIES.len()],
    }
}

pub fn elements(timeline: &Timeline, style: Style, measure: Measure) -> Vec<Element> {
    let style = Style { background: None, stroke_style: StrokeStyle::Solid, opacity: 100, round: false, ..style };
    let font = style.font;
    let line_height = |size: f32| measure("Ag", size, font).1;
    let ink = style.stroke;
    let mut seed = 1;
    let mut next = |kind: Kind, id: String| {
        seed += 1;
        Element::new(kind, id, seed, style, vec2(0., 0.))
    };
    // 一个写着字的圆角框；高度按字算，宽度固定，字多了换行
    let boxed = |next: &mut dyn FnMut(Kind, String) -> Element, id: String, content: &str, fill: Color, stroke: Color, text: Option<Color>| {
        let mut element = next(Kind::Rectangle, id);
        element.text = content.to_string();
        element.style.font_size = TEXT_SIZE;
        element.style.background = Some(fill);
        element.style.fill = FillStyle::Solid;
        element.style.stroke = stroke;
        element.style.stroke_width = STROKE_WIDTH;
        element.style.round = true;
        // 字是正文的颜色（深的主题色上是白字），不跟着描边
        element.text_color = Some(text.unwrap_or(ink));
        element.width = BOX_WIDTH;
        element.height = layout::needed_height(&element, measure).max(BOX_MIN_HEIGHT);
        element
    };
    if timeline.periods.is_empty() && timeline.sections.is_empty() {
        return Vec::new();
    }

    // 每个时期的颜色：有分组按分组，没分组按时期；第一个分组之前的时期是灰的
    let has_sections = !timeline.sections.is_empty();
    let period_colors: Vec<Colors> = timeline
        .periods
        .iter()
        .enumerate()
        .map(|(index, period)| match (has_sections, period.section) {
            (true, Some(section)) => colors_of(timeline, section),
            (true, None) => MUTED,
            (false, _) => colors_of(timeline, index),
        })
        .collect();
    // 一列一个时期：先是不在分组里的，再按分组排；没有时期的空分组也占一列，放它的标题
    let mut slots: Vec<(Option<usize>, Option<usize>)> =
        (0..timeline.periods.len()).filter(|index| timeline.periods[*index].section.is_none()).map(|index| (Some(index), None)).collect();
    for section in 0..timeline.sections.len() {
        let members: Vec<usize> = (0..timeline.periods.len()).filter(|index| timeline.periods[*index].section == Some(section)).collect();
        if members.is_empty() {
            slots.push((None, Some(section)));
        }
        slots.extend(members.into_iter().map(|index| (Some(index), Some(section))));
    }
    // 先把框都做出来，再按横排还是竖排放
    let mut periods: Vec<Element> = Vec::new();
    let mut events: Vec<Vec<Element>> = Vec::new();
    for (index, period) in timeline.periods.iter().enumerate() {
        let colors = period_colors[index];
        periods.push(boxed(&mut next, format!("period-{index}"), &period.label, colors.period, colors.stroke, colors.text));
        events.push(
            period
                .events
                .iter()
                .enumerate()
                .map(|(number, event)| boxed(&mut next, format!("period-{index}-event-{number}"), event, colors.event, colors.stroke, None))
                .collect(),
        );
    }
    let mut headers: Vec<Element> = timeline
        .sections
        .iter()
        .enumerate()
        .map(|(index, name)| {
            let colors = colors_of(timeline, index);
            boxed(&mut next, format!("section-{index}"), name, colors.section, colors.stroke, colors.text)
        })
        .collect();

    let title_height = if timeline.title.is_empty() { 0. } else { line_height(TITLE_SIZE) + ROW_GAP * 2. };
    let header_size = if timeline.vertical { BOX_WIDTH } else { headers.iter().map(|header| header.height).fold(0., f32::max) };
    let period_size = if timeline.vertical { BOX_WIDTH } else { periods.iter().map(|period| period.height).fold(BOX_MIN_HEIGHT, f32::max) };
    // 主方向：横排是从左往右，竖排是从上往下；交叉方向上依次是分组标题、时期、轴、事件
    let cross_start = if timeline.vertical { 0. } else { title_height };
    let period_cross = cross_start + if has_sections { header_size + ROW_GAP } else { 0. };
    let axis_cross = period_cross + period_size + AXIS_GAP;
    let events_cross = axis_cross + AXIS_GAP;
    // 每列在主方向上多长：横排都是一个框宽；竖排是这一行里最高的那个框
    let lengths: Vec<f32> = slots
        .iter()
        .map(|(period, _)| match (timeline.vertical, period) {
            (false, _) => BOX_WIDTH,
            (true, Some(index)) => events[*index].iter().map(|event| event.height).fold(periods[*index].height, f32::max),
            (true, None) => headers.iter().map(|header| header.height).fold(BOX_MIN_HEIGHT, f32::max),
        })
        .collect();
    // 竖排时轴从上往下，伸出去的那截不能压着标题
    let main_start = if timeline.vertical { title_height + AXIS_OVERHANG } else { 0. };
    let mut starts = Vec::new();
    let mut cursor = main_start;
    for length in &lengths {
        starts.push(cursor);
        cursor += length + COLUMN_GAP;
    }
    let main_end = cursor - COLUMN_GAP;
    let place = |main: f32, cross: f32, main_size: f32, cross_size: f32| {
        if timeline.vertical { Rect { x: cross, y: main, w: cross_size, h: main_size } } else { Rect { x: main, y: cross, w: main_size, h: cross_size } }
    };
    let set = |element: &mut Element, rect: Rect| (element.x, element.y, element.width, element.height) = (rect.x, rect.y, rect.w, rect.h);

    let mut elements = Vec::new();
    // 分组标题横跨它的几列
    for (index, header) in headers.iter_mut().enumerate() {
        let columns: Vec<usize> = (0..slots.len()).filter(|slot| slots[*slot].1 == Some(index)).collect();
        let (Some(&first), Some(&last)) = (columns.first(), columns.last()) else {
            continue;
        };
        let main = starts[first];
        set(header, place(main, cross_start, starts[last] + lengths[last] - main, header_size));
    }
    elements.extend(headers);
    // 轴：一根带箭头的粗线
    let mut axis = next(Kind::Arrow, "axis".into());
    let (from, to) = (main_start - AXIS_OVERHANG, main_end + AXIS_OVERHANG);
    let points = if timeline.vertical { [vec2(axis_cross, from), vec2(axis_cross, to)] } else { [vec2(from, axis_cross), vec2(to, axis_cross)] };
    axis.set_absolute_points(&points);
    axis.style.stroke_width = STROKE_WIDTH;
    axis.style.arrow = ArrowKind::Straight;
    axis.end_head = Some(Head::Arrow);
    elements.push(axis);
    // 时期：框、轴上的点、连到事件的虚线、事件，编成一组
    for (slot, (period, _)) in slots.iter().enumerate() {
        let Some(index) = *period else {
            continue;
        };
        let group = vec![format!("period-{index}-group")];
        let main = starts[slot];
        let center = main + lengths[slot] / 2.;
        let colors = period_colors[index];
        let mut parts = Vec::new();
        // 竖排时一行里的框上下居中
        let mut period_box = periods[index].clone();
        let (main_size, cross_size) = if timeline.vertical { (period_box.height, BOX_WIDTH) } else { (BOX_WIDTH, period_size) };
        set(&mut period_box, place(center - main_size / 2., period_cross, main_size, cross_size));
        let mut cross = events_cross;
        let mut boxes = Vec::new();
        for event in &events[index] {
            let mut event = event.clone();
            let size = if timeline.vertical { event.width } else { event.height };
            let (main_size, cross_size) = if timeline.vertical { (event.height, BOX_WIDTH) } else { (BOX_WIDTH, size) };
            set(&mut event, place(center - main_size / 2., cross, main_size, cross_size));
            cross += cross_size + EVENT_GAP;
            boxes.push(event);
        }
        if !boxes.is_empty() {
            let mut connector = next(Kind::Line, format!("period-{index}-link"));
            let (begin, end) = (period_cross + period_size, cross - EVENT_GAP);
            let points = if timeline.vertical { [vec2(begin, center), vec2(end, center)] } else { [vec2(center, begin), vec2(center, end)] };
            connector.set_absolute_points(&points);
            connector.style.stroke = CONNECTOR;
            connector.style.stroke_style = StrokeStyle::Dashed;
            connector.style.arrow = ArrowKind::Straight;
            parts.push(connector);
        }
        let mut dot = next(Kind::Ellipse, format!("period-{index}-dot"));
        let spot = if timeline.vertical { vec2(axis_cross, center) } else { vec2(center, axis_cross) };
        (dot.x, dot.y, dot.width, dot.height) = (spot.x - DOT / 2., spot.y - DOT / 2., DOT, DOT);
        dot.style.background = Some(colors.stroke);
        dot.style.fill = FillStyle::Solid;
        dot.style.stroke = colors.stroke;
        parts.push(dot);
        parts.push(period_box);
        parts.extend(boxes);
        for part in &mut parts {
            part.groups = group.clone();
        }
        elements.extend(parts);
    }
    // 标题按排好的整体居中，放在最上面
    if !timeline.title.is_empty() {
        let mut title = next(Kind::Text, "timeline-title".into());
        title.text = timeline.title.clone();
        title.style.font_size = TITLE_SIZE;
        title.width = timeline.title.lines().map(|line| measure(line, TITLE_SIZE, font).0).fold(0., f32::max);
        title.height = line_height(TITLE_SIZE) * timeline.title.lines().count().max(1) as f32;
        let area = crate::whiteboard::render::extent(elements.iter()).unwrap_or_default();
        (title.x, title.y) = (area.x + area.w / 2. - title.width / 2., ROW_GAP / 2.);
        elements.insert(0, title);
    }
    elements
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::layout::tests::measure;

    const SAMPLE: &str = "timeline
    title History
    2001 : Before
    section Early
        2002 : Friendster
        2003 : MySpace
             : LinkedIn
    section Empty
    section Late
        2010 : Instagram : Pinterest
        2011
";

    #[test]
    fn periods_events_and_sections_are_read() {
        assert!(is_timeline(SAMPLE));
        let timeline = parse(SAMPLE);
        assert_eq!(timeline.title, "History");
        assert_eq!(timeline.sections, vec!["Early".to_string(), "Empty".to_string(), "Late".to_string()]);
        let periods: Vec<(&str, usize, Option<usize>)> = timeline.periods.iter().map(|period| (period.label.as_str(), period.events.len(), period.section)).collect();
        assert_eq!(periods, vec![("2001", 1, None), ("2002", 1, Some(0)), ("2003", 2, Some(0)), ("2010", 2, Some(2)), ("2011", 0, Some(2))]);
        // 主题颜色、竖排
        let themed = parse("---\nconfig:\n  themeVariables:\n    cScale0: \"#1864ab\"\n    cScale2: rebeccapurple\n---\ntimeline TD\n  2002 : A\n");
        assert!(themed.vertical);
        assert_eq!(themed.palette, vec![(0, Color(0x18, 0x64, 0xab)), (2, Color(0x66, 0x33, 0x99))]);
        assert!(parse("%%{init: { 'timeline': { 'disableMulticolor': true } } }%%\ntimeline\n  2002 : A\n").single);
    }

    #[test]
    fn periods_line_up_on_an_axis_with_their_events_below() {
        let timeline = parse(SAMPLE);
        let elements = elements(&timeline, Style::default(), measure);
        let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("{id}"));
        // 时期从左往右，事件在轴下面往下摞，和时期一组
        let (first, second) = (find("period-1"), find("period-2"));
        assert!(second.x > first.x && (second.y - first.y).abs() < 0.5);
        let axis = find("axis").absolute_points();
        let (linkedin, myspace) = (find("period-2-event-1"), find("period-2-event-0"));
        assert!(myspace.y > axis[0].y && linkedin.y > myspace.bounds().bottom());
        assert!(linkedin.groups == second.groups && !second.groups.is_empty());
        // 分组标题横跨它的时期，空分组也有标题
        let early = find("section-0");
        assert!(early.x <= first.x && early.bounds().right() >= second.bounds().right() - 0.5 && early.bounds().bottom() < first.y);
        assert!(find("section-1").width > 0.);
        // 分组之前的时期是灰的，每个分组一种颜色
        assert_eq!(find("period-0").style.background, Some(MUTED.period));
        assert_ne!(find("period-1").style.background, find("period-3").style.background);
        // 没有事件的时期只有框和点
        assert!(elements.iter().all(|element| !element.id.starts_with("period-4-event")));
        assert!(find("period-4-dot").groups == find("period-4").groups);
    }

    #[test]
    fn top_to_bottom_timelines_turn_sideways() {
        let timeline = parse("timeline TD\n  section A\n    2002 : One : Two\n    2003 : Three\n");
        let elements = elements(&timeline, Style::default(), measure);
        let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("{id}"));
        let (first, second) = (find("period-0"), find("period-1"));
        // 框里的字是黑的
        assert_eq!(first.text_color, Some(Style::default().stroke));
        // 时期从上往下，事件在右边往右排
        assert!(second.y > first.y && (second.x - first.x).abs() < 0.5);
        assert!(find("period-0-event-1").x > find("period-0-event-0").x && find("period-0-event-0").x > first.x);
        // 主题颜色深时字是白的
        let dark = parse("---\nconfig:\n  themeVariables:\n    cScale0: \"#1864ab\"\n---\ntimeline\n  2002 : A\n");
        let shapes = super::elements(&dark, Style::default(), measure);
        assert_eq!(shapes.iter().find(|element| element.id == "period-0").unwrap().text_color, Some(Color::WHITE));
    }
}
