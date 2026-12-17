//! Mermaid 时序图：自己解析、自己排，转成能编辑的图形。
//!
//! 布局库对时序图支持得不全：异步消息（-)）、丢失的消息（-x）和 loop 都会丢，参与者和 actor
//! 也分不出来，所以和 ER 图一样不用它。参与者一列一列排开，消息从上往下一行一行排：
//! - 每个参与者的头、生命线、脚和激活条编成一组，拖着一起走
//! - 消息是一条横的箭头，上面写字，箭头和字一组；自己发给自己的消息是一个小折返
//! - note 是浅黄色的块，loop / alt / opt / par / critical / break 是带标签的框，else、and 处画虚线分开
//!
//! 转换方式参考 mermaid-to-excalidraw（MIT）。

use crate::whiteboard::core::layout::Measure;
use crate::whiteboard::core::model::{ArrowKind, Color, Element, FillStyle, Head, Kind, StrokeStyle, Style, Vec2, vec2};

/// 参与者的名字、消息、注释的字号
const HEAD_SIZE: f32 = 16.;
const TEXT_SIZE: f32 = 14.;
/// 参与者方框：左右边距、上下边距、最窄多宽、最矮多高
const HEAD_SIDE: f32 = 16.;
const HEAD_PADDING: f32 = 12.;
const HEAD_MIN_WIDTH: f32 = 110.;
const HEAD_MIN_HEIGHT: f32 = 44.;
/// actor 画成小人：头的大小、身子、手、腿，名字写在下面
const FIGURE_HEAD: f32 = 16.;
const FIGURE_BODY: f32 = 18.;
const FIGURE_ARM: f32 = 13.;
const FIGURE_LEG: f32 = 12.;
const FIGURE_LABEL_GAP: f32 = 4.;
/// 参与者之间至少隔这么宽；消息的字两边各留这么多
const COLUMN_GAP: f32 = 48.;
const LABEL_SIDE: f32 = 24.;
/// 一行消息：上面空多少，字离箭头多远
const ROW_GAP: f32 = 18.;
const LABEL_GAP: f32 = 4.;
/// 自己发给自己的消息往右伸多远、往下折多少
const SELF_REACH: f32 = 36.;
const SELF_DROP: f32 = 24.;
/// 激活条的宽，套着激活时往右错开多少
const ACTIVATION_WIDTH: f32 = 12.;
const ACTIVATION_SHIFT: f32 = 6.;
const ACTIVATION_FILL: Color = Color(0xe9, 0xec, 0xef);
/// 注释：边距、离生命线多远、over 时伸出参与者多少；浅黄色和 Excalidraw 调色板里的一样
const NOTE_PADDING: f32 = 10.;
const NOTE_SIDE_GAP: f32 = 12.;
const NOTE_OVERHANG: f32 = 40.;
const NOTE_FILL: Color = Color(0xff, 0xf3, 0xbf);
/// loop、alt 这些框：左右比参与者宽出多少，里面每多套一层再宽多少；标签块的边距和底色
const BLOCK_PADDING: f32 = 14.;
const BLOCK_NEST: f32 = 8.;
const BLOCK_TAB_PADDING: f32 = 6.;
const BLOCK_GAP: f32 = 10.;
const BLOCK_STROKE: Color = Color(0x86, 0x8e, 0x96);
/// 自动编号的小圆
const NUMBER_SIZE: f32 = 20.;
const NUMBER_FONT: f32 = 11.;
/// 参与者分组（box）的框比里面的参与者宽出多少
const BOX_PADDING: f32 = 10.;

/// 一条消息的线：虚线还是实线，两头画什么。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub dashed: bool,
    pub start: Option<Head>,
    pub end: Option<Head>,
}

/// 消息箭头的写法，长的在前面，免得 ->> 被当成 ->。
/// ->> 是实心箭头，-) 是异步的开口箭头，-x 是丢失的消息（画成一道横杠），-> 没有箭头。
const ARROWS: [(&str, Line); 12] = [
    ("<<-->>", Line { dashed: true, start: Some(Head::Triangle), end: Some(Head::Triangle) }),
    ("<<->>", Line { dashed: false, start: Some(Head::Triangle), end: Some(Head::Triangle) }),
    ("-->>", Line { dashed: true, start: None, end: Some(Head::Triangle) }),
    ("->>", Line { dashed: false, start: None, end: Some(Head::Triangle) }),
    ("--x", Line { dashed: true, start: None, end: Some(Head::Bar) }),
    ("-x", Line { dashed: false, start: None, end: Some(Head::Bar) }),
    ("--)", Line { dashed: true, start: None, end: Some(Head::Arrow) }),
    ("-)", Line { dashed: false, start: None, end: Some(Head::Arrow) }),
    ("-->", Line { dashed: true, start: None, end: None }),
    ("->", Line { dashed: false, start: None, end: None }),
    // 少见的写法：双向的开口箭头
    ("<-->", Line { dashed: true, start: Some(Head::Arrow), end: Some(Head::Arrow) }),
    ("<->", Line { dashed: false, start: Some(Head::Arrow), end: Some(Head::Arrow) }),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Participant {
    pub id: String,
    pub label: String,
    pub actor: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    Left,
    Right,
    Over,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// 一条消息。activate：发完以后接收方开始激活（+）；deactivate：发送方结束激活（-）
    Message { from: usize, to: usize, line: Line, text: String, activate: bool, deactivate: bool },
    Activate(usize, bool),
    Note { place: Place, first: usize, last: usize, text: String },
    /// loop、alt、opt、par、critical、break、rect 开始；rect 只是一块底色
    Open { kind: String, text: String, fill: Option<Color> },
    /// else、and、option：同一个框里的下一段
    Section { text: String },
    Close,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sequence {
    pub participants: Vec<Participant>,
    pub events: Vec<Event>,
    pub autonumber: bool,
    /// 参与者分组：标题、底色、包含的参与者
    pub boxes: Vec<(String, Option<Color>, Vec<usize>)>,
}

impl Sequence {
    fn ensure(&mut self, id: &str) -> usize {
        match self.participants.iter().position(|participant| participant.id == id) {
            Some(index) => index,
            None => {
                self.participants.push(Participant { id: id.to_string(), label: id.to_string(), actor: false });
                self.participants.len() - 1
            }
        }
    }
}

/// 第一行有内容的是不是 sequenceDiagram。
pub fn is_sequence(source: &str) -> bool {
    source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("%%"))
        .is_some_and(|line| line.starts_with("sequenceDiagram"))
}

/// Mermaid 文字里的换行和转义。
fn clean(text: &str) -> String {
    let mut text = text.trim().to_string();
    for tag in ["<br/>", "<br />", "<br>", "<BR>", "<BR/>"] {
        text = text.replace(tag, "\n");
    }
    text.replace("#59;", ";").replace("#35;", "#").lines().map(str::trim).collect::<Vec<_>>().join("\n")
}

/// 颜色：#hex、rgb()、rgba()（按透明度和白色混合）和常见的颜色名。
pub(crate) fn color(text: &str) -> Option<Color> {
    let text = text.trim();
    if let Some(found) = Color::parse(text) {
        return Some(found);
    }
    let lower = text.to_ascii_lowercase();
    if let Some(inner) = lower.strip_prefix("rgba(").or_else(|| lower.strip_prefix("rgb(")).and_then(|rest| rest.strip_suffix(')')) {
        let parts: Vec<f32> = inner.split(',').filter_map(|part| part.trim().parse().ok()).collect();
        let alpha = parts.get(3).copied().unwrap_or(1.).clamp(0., 1.);
        let mix = |value: f32| (255. - (255. - value.clamp(0., 255.)) * alpha).round() as u8;
        return (parts.len() >= 3).then(|| Color(mix(parts[0]), mix(parts[1]), mix(parts[2])));
    }
    let named = [
        ("aqua", "#00ffff"),
        ("lightblue", "#add8e6"),
        ("lightgreen", "#90ee90"),
        ("lightyellow", "#ffffe0"),
        ("lightgrey", "#d3d3d3"),
        ("lightgray", "#d3d3d3"),
        ("pink", "#ffc0cb"),
        ("orange", "#ffa500"),
        ("purple", "#800080"),
        ("grey", "#808080"),
        ("gray", "#808080"),
        ("white", "#ffffff"),
        ("red", "#ff0000"),
        ("green", "#008000"),
        ("blue", "#0000ff"),
        ("yellow", "#ffff00"),
        ("lavender", "#e6e6fa"),
        ("beige", "#f5f5dc"),
        ("wheat", "#f5deb3"),
        ("rebeccapurple", "#663399"),
    ];
    named.iter().find(|(name, _)| *name == lower).and_then(|(_, hex)| Color::parse(hex))
}

/// 一行里的消息：（发送方，线，+ 还是 -，接收方，字）。箭头取最靠前的那个位置上最长的写法。
fn message(line: &str) -> Option<(&str, Line, Option<char>, &str, &str)> {
    let (head, text) = match line.find(':') {
        Some(colon) => (&line[..colon], &line[colon + 1..]),
        None => (line, ""),
    };
    let (at, arrow, kind) = head
        .char_indices()
        .filter(|(_, character)| matches!(character, '-' | '<'))
        .find_map(|(index, _)| ARROWS.iter().find(|(arrow, _)| head[index..].starts_with(arrow)).map(|(arrow, kind)| (index, *arrow, *kind)))?;
    let from = head[..at].trim();
    let mut rest = head[at + arrow.len()..].trim();
    let sign = rest.chars().next().filter(|character| matches!(character, '+' | '-'));
    if let Some(sign) = sign {
        rest = rest[sign.len_utf8()..].trim();
    }
    (!from.is_empty() && !rest.is_empty()).then_some((from, kind, sign, rest, text))
}

/// participant / actor 后面的部分：id 和显示的名字（as 后面的）。
fn declared(rest: &str) -> (String, String) {
    let rest = rest.trim();
    match rest.find(" as ") {
        Some(at) => (rest[..at].trim().trim_matches('"').to_string(), clean(&rest[at + 4..])),
        None => {
            let id = rest.trim_matches('"').to_string();
            (id.clone(), clean(&id))
        }
    }
}

pub fn parse(source: &str) -> Sequence {
    let mut sequence = Sequence::default();
    // 还没关上的框有几层；不在框里时 end 关的是参与者分组
    let mut open = 0;
    let mut grouping: Option<usize> = None;
    for raw in source.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let word = line.split_whitespace().next().unwrap_or("");
        let lower = word.to_ascii_lowercase();
        let rest = line[word.len()..].trim();
        match lower.as_str() {
            "sequencediagram" | "title" | "acctitle" | "accdescr" | "destroy" | "links" | "link" | "properties" | "details" => {}
            "autonumber" => sequence.autonumber = !rest.eq_ignore_ascii_case("off"),
            "participant" | "actor" | "create" => {
                // create participant X / create actor X
                let (actor, rest) = match lower.as_str() {
                    "create" => {
                        let kind = rest.split_whitespace().next().unwrap_or("");
                        (kind.eq_ignore_ascii_case("actor"), rest[kind.len()..].trim())
                    }
                    kind => (kind == "actor", rest),
                };
                let (id, label) = declared(rest);
                if id.is_empty() {
                    continue;
                }
                let index = sequence.ensure(&id);
                sequence.participants[index].label = label;
                sequence.participants[index].actor = actor;
                if let Some(group) = grouping {
                    sequence.boxes[group].2.push(index);
                }
            }
            "box" => {
                // box 颜色 标题：颜色可以不写
                let (fill, title) = if rest.to_ascii_lowercase().starts_with("rgb") {
                    let end = rest.find(')').map_or(rest.len(), |end| end + 1);
                    (color(&rest[..end]), rest[end..].trim())
                } else {
                    let first = rest.split_whitespace().next().unwrap_or("");
                    match color(first) {
                        Some(found) => (Some(found), rest[first.len()..].trim()),
                        None if first.eq_ignore_ascii_case("transparent") => (None, rest[first.len()..].trim()),
                        None => (None, rest),
                    }
                };
                sequence.boxes.push((clean(title), fill, Vec::new()));
                grouping = Some(sequence.boxes.len() - 1);
            }
            "activate" | "deactivate" => {
                let index = sequence.ensure(rest);
                sequence.events.push(Event::Activate(index, lower == "activate"));
            }
            "note" => {
                let lowered = rest.to_ascii_lowercase();
                let (place, skip) = if lowered.starts_with("left of") {
                    (Place::Left, 7)
                } else if lowered.starts_with("right of") {
                    (Place::Right, 8)
                } else if lowered.starts_with("over") {
                    (Place::Over, 4)
                } else {
                    continue;
                };
                let rest = &rest[skip..];
                let (who, text) = rest.split_once(':').unwrap_or((rest, ""));
                let ids: Vec<usize> = who.split(',').map(str::trim).filter(|id| !id.is_empty()).map(|id| sequence.ensure(id)).collect();
                let (Some(&first), Some(&last)) = (ids.first(), ids.last()) else {
                    continue;
                };
                sequence.events.push(Event::Note { place, first, last, text: clean(text) });
            }
            "loop" | "alt" | "opt" | "par" | "critical" | "break" | "rect" => {
                open += 1;
                let fill = (lower == "rect").then(|| color(rest)).flatten();
                let text = if lower == "rect" { String::new() } else { clean(rest) };
                sequence.events.push(Event::Open { kind: lower, text, fill });
            }
            "else" | "and" | "option" if open > 0 => sequence.events.push(Event::Section { text: clean(rest) }),
            "end" => {
                if open > 0 {
                    open -= 1;
                    sequence.events.push(Event::Close);
                } else {
                    grouping = None;
                }
            }
            _ => {
                let Some((from, line, sign, to, text)) = message(line) else {
                    continue;
                };
                let (from, to) = (sequence.ensure(from), sequence.ensure(to));
                sequence.events.push(Event::Message {
                    from,
                    to,
                    line,
                    text: clean(text),
                    activate: sign == Some('+'),
                    deactivate: sign == Some('-'),
                });
            }
        }
    }
    // 没写 end 的框补上
    for _ in 0..open {
        sequence.events.push(Event::Close);
    }
    sequence
}

/// 排版时还没关上的框。
struct Block {
    kind: String,
    text: String,
    fill: Option<Color>,
    top: f32,
    /// 里面的东西左右占到哪里
    left: f32,
    right: f32,
    /// else、and 的位置和写的字
    sections: Vec<(f32, String)>,
    /// 里面还套着几层框
    inner: usize,
}

pub fn elements(sequence: &Sequence, style: Style, measure: Measure) -> Vec<Element> {
    let style = Style { background: None, stroke_style: StrokeStyle::Solid, opacity: 100, round: false, ..style };
    let font = style.font;
    let line_height = |size: f32| measure("Ag", size, font).1;
    let text_size = |text: &str, size: f32| {
        let lines: Vec<&str> = if text.is_empty() { Vec::new() } else { text.lines().collect() };
        let width = lines.iter().map(|line| measure(line, size, font).0).fold(0., f32::max);
        vec2(width, line_height(size) * lines.len() as f32)
    };
    let mut seed = 1;
    let mut next = |kind: Kind, id: String| {
        seed += 1;
        Element::new(kind, id, seed, style, vec2(0., 0.))
    };
    let count = sequence.participants.len();
    if count == 0 {
        return Vec::new();
    }

    // 参与者的宽高：方框按名字算；actor 是小人，名字写在下面
    let figure = FIGURE_HEAD + FIGURE_BODY + FIGURE_LEG + FIGURE_LABEL_GAP;
    let sizes: Vec<Vec2> = sequence
        .participants
        .iter()
        .map(|participant| {
            let label = text_size(&participant.label, HEAD_SIZE);
            if participant.actor {
                vec2(label.x.max(FIGURE_ARM * 2.), figure + label.y)
            } else {
                vec2((label.x + HEAD_SIDE * 2.).max(HEAD_MIN_WIDTH), (label.y + HEAD_PADDING * 2.).max(HEAD_MIN_HEIGHT))
            }
        })
        .collect();
    let header = sizes.iter().map(|size| size.y).fold(0., f32::max);

    // 相邻两列中心之间至少多远：放得下两边的方框，还有中间消息、注释的字
    let mut gaps: Vec<f32> = (0..count.saturating_sub(1)).map(|index| (sizes[index].x + sizes[index + 1].x) / 2. + COLUMN_GAP).collect();
    let need = |gaps: &mut Vec<f32>, from: usize, to: usize, width: f32| {
        let (low, high) = (from.min(to), from.max(to));
        if high == low || high > gaps.len() {
            return;
        }
        let have: f32 = gaps[low..high].iter().sum();
        if have < width {
            let extra = (width - have) / (high - low) as f32;
            for gap in &mut gaps[low..high] {
                *gap += extra;
            }
        }
    };
    for event in &sequence.events {
        match event {
            Event::Message { from, to, text, .. } if from != to => {
                need(&mut gaps, *from, *to, text_size(text, TEXT_SIZE).x + LABEL_SIDE * 2.);
            }
            Event::Message { from, text, .. } => {
                need(&mut gaps, *from, from + 1, SELF_REACH + text_size(text, TEXT_SIZE).x + LABEL_SIDE + sizes.get(from + 1).map_or(0., |size| size.x / 2.));
            }
            Event::Note { place, first, last, text } => {
                let width = text_size(text, TEXT_SIZE).x + NOTE_PADDING * 2. + NOTE_SIDE_GAP * 2. + ACTIVATION_WIDTH;
                match place {
                    Place::Right => need(&mut gaps, *first, first + 1, width + sizes.get(first + 1).map_or(0., |size| size.x / 2.)),
                    Place::Left if *first > 0 => need(&mut gaps, first - 1, *first, width + sizes[first - 1].x / 2.),
                    Place::Over if first != last => need(&mut gaps, *first, *last, width - NOTE_OVERHANG * 2.),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let mut centers = vec![sizes[0].x / 2.];
    for gap in &gaps {
        let last = *centers.last().expect("at least one column");
        centers.push(last + gap);
    }

    // 从上往下一件一件排
    let mut cursor = header + ROW_GAP;
    let mut last_arrow = cursor;
    // 每个参与者正在激活的开始位置（可以套好几层）
    let mut active: Vec<Vec<f32>> = vec![Vec::new(); count];
    let mut activations: Vec<(usize, usize, f32, f32)> = Vec::new();
    let mut blocks: Vec<Block> = Vec::new();
    let mut closed: Vec<(Block, f32, usize)> = Vec::new();
    let mut messages: Vec<Element> = Vec::new();
    let mut notes: Vec<Element> = Vec::new();
    let mut number = 0;
    // 线头接在生命线上，正在激活时接在激活条的边上
    let edge = |active: &Vec<Vec<f32>>, who: usize, toward: f32| {
        let depth = active[who].len();
        if depth == 0 {
            return centers[who];
        }
        let middle = centers[who] + (depth - 1) as f32 * ACTIVATION_SHIFT;
        if toward >= middle { middle + ACTIVATION_WIDTH / 2. } else { middle - ACTIVATION_WIDTH / 2. }
    };
    let widen = |blocks: &mut Vec<Block>, left: f32, right: f32| {
        for block in blocks.iter_mut() {
            block.left = block.left.min(left);
            block.right = block.right.max(right);
        }
    };
    for (index, event) in sequence.events.iter().enumerate() {
        match event {
            Event::Message { from, to, line, text, activate, deactivate } => {
                let label = text_size(text, TEXT_SIZE);
                let group = vec![format!("message-{index}-group")];
                let mut parts = Vec::new();
                let (start, end, label_at);
                if from == to {
                    // 自己发给自己：和 Mermaid 一样往右绕一个弯回到生命线（曲线，存文件再读回来还是曲线）
                    let y = cursor + label.y.max(0.) / 2.;
                    let x = edge(&active, *from, f32::MAX);
                    let back = if *activate { x + ACTIVATION_SHIFT } else { x };
                    let points = [vec2(x, y), vec2(x + SELF_REACH, y + SELF_DROP / 2.), vec2(back, y + SELF_DROP)];
                    let mut arrow = next(Kind::Arrow, format!("message-{index}"));
                    arrow.set_absolute_points(&points);
                    (start, end) = (points[0], points[2]);
                    parts.push(arrow);
                    label_at = vec2(x + SELF_REACH + LABEL_GAP * 2., y + SELF_DROP / 2. - label.y / 2.);
                    last_arrow = y + SELF_DROP;
                    cursor = y + SELF_DROP + ROW_GAP;
                } else {
                    let y = cursor + label.y + LABEL_GAP;
                    // + 在发完以后才开始激活，但箭头已经画到激活条边上
                    if *activate {
                        active[*to].push(y);
                    }
                    let x1 = edge(&active, *from, centers[*to]);
                    let x2 = edge(&active, *to, centers[*from]);
                    if *activate {
                        active[*to].pop();
                    }
                    let mut arrow = next(Kind::Arrow, format!("message-{index}"));
                    arrow.set_absolute_points(&[vec2(x1, y), vec2(x2, y)]);
                    (start, end) = (vec2(x1, y), vec2(x2, y));
                    parts.push(arrow);
                    label_at = vec2((x1 + x2) / 2. - label.x / 2., y - LABEL_GAP - label.y);
                    last_arrow = y;
                    cursor = y + ROW_GAP;
                }
                if let Some(arrow) = parts.first_mut() {
                    arrow.kind = if line.start.is_some() || line.end.is_some() { Kind::Arrow } else { Kind::Line };
                    arrow.style.arrow = if from == to { ArrowKind::Curve } else { ArrowKind::Straight };
                    (arrow.start_head, arrow.end_head) = (line.start, line.end);
                    if line.dashed {
                        arrow.style.stroke_style = StrokeStyle::Dashed;
                    }
                }
                if !text.is_empty() {
                    let mut words = next(Kind::Text, format!("message-{index}-text"));
                    words.text = text.clone();
                    words.style.font_size = TEXT_SIZE;
                    (words.x, words.y, words.width, words.height) = (label_at.x, label_at.y, label.x, label.y);
                    parts.push(words);
                }
                if sequence.autonumber {
                    number += 1;
                    let mut badge = next(Kind::Ellipse, format!("message-{index}-number"));
                    (badge.x, badge.y, badge.width, badge.height) = (start.x - NUMBER_SIZE / 2., start.y - NUMBER_SIZE / 2., NUMBER_SIZE, NUMBER_SIZE);
                    badge.style.background = Some(badge.style.stroke);
                    badge.style.fill = FillStyle::Solid;
                    badge.style.font_size = NUMBER_FONT;
                    badge.text = number.to_string();
                    badge.text_color = Some(Color::WHITE);
                    parts.push(badge);
                }
                let left = parts.iter().map(|part| part.bounds().x).fold(start.x.min(end.x), f32::min);
                let right = parts.iter().map(|part| part.bounds().right()).fold(start.x.max(end.x), f32::max);
                widen(&mut blocks, left, right);
                for part in &mut parts {
                    part.groups = group.clone();
                }
                messages.extend(parts);
                if *activate {
                    active[*to].push(last_arrow);
                }
                if *deactivate {
                    if let Some(begin) = active[*from].pop() {
                        activations.push((*from, active[*from].len(), begin, last_arrow));
                    }
                }
            }
            Event::Activate(who, true) => active[*who].push(last_arrow),
            Event::Activate(who, false) => {
                if let Some(begin) = active[*who].pop() {
                    activations.push((*who, active[*who].len(), begin, last_arrow.max(begin + ACTIVATION_WIDTH)));
                }
            }
            Event::Note { place, first, last, text } => {
                let label = text_size(text, TEXT_SIZE);
                let width = label.x + NOTE_PADDING * 2.;
                let x = match place {
                    Place::Left => centers[*first] - ACTIVATION_WIDTH / 2. - NOTE_SIDE_GAP - width,
                    Place::Right => centers[*first] + ACTIVATION_WIDTH / 2. + NOTE_SIDE_GAP,
                    Place::Over => {
                        let (low, high) = (centers[*first].min(centers[*last]), centers[*first].max(centers[*last]));
                        let span = (high - low + NOTE_OVERHANG * 2.).max(width);
                        (low + high) / 2. - span / 2.
                    }
                };
                let span = match place {
                    Place::Over => {
                        let (low, high) = (centers[*first].min(centers[*last]), centers[*first].max(centers[*last]));
                        (high - low + NOTE_OVERHANG * 2.).max(width)
                    }
                    _ => width,
                };
                let mut note = next(Kind::Rectangle, format!("note-{index}"));
                (note.x, note.y, note.width, note.height) = (x, cursor, span, label.y + NOTE_PADDING * 2.);
                note.text = text.clone();
                note.style.font_size = TEXT_SIZE;
                note.style.background = Some(NOTE_FILL);
                note.style.fill = FillStyle::Solid;
                widen(&mut blocks, note.x, note.x + note.width);
                cursor += note.height + ROW_GAP;
                notes.push(note);
            }
            Event::Open { kind, text, fill } => {
                let tab = text_size(kind, TEXT_SIZE).y.max(text_size(text, TEXT_SIZE).y) + BLOCK_TAB_PADDING * 2.;
                blocks.push(Block {
                    kind: kind.clone(),
                    text: text.clone(),
                    fill: *fill,
                    top: cursor,
                    left: f32::MAX,
                    right: f32::MIN,
                    sections: Vec::new(),
                    inner: 0,
                });
                cursor += if kind == "rect" { BLOCK_GAP } else { tab + BLOCK_GAP };
            }
            Event::Section { text } => {
                let height = text_size(text, TEXT_SIZE).y.max(line_height(TEXT_SIZE)) + BLOCK_TAB_PADDING * 2.;
                if let Some(block) = blocks.last_mut() {
                    block.sections.push((cursor, text.clone()));
                }
                cursor += height + BLOCK_GAP / 2.;
            }
            Event::Close => {
                if let Some(block) = blocks.pop() {
                    let (left, right, inner) = (block.left, block.right, block.inner);
                    if let Some(parent) = blocks.last_mut() {
                        parent.inner = parent.inner.max(inner + 1);
                    }
                    widen(&mut blocks, left, right);
                    closed.push((block, cursor, inner));
                    cursor += BLOCK_GAP;
                }
            }
        }
    }
    // 没关上的激活一直到最后
    for (who, stack) in active.iter().enumerate() {
        for (depth, begin) in stack.iter().enumerate() {
            activations.push((who, depth, *begin, cursor.max(begin + ACTIVATION_WIDTH)));
        }
    }
    let bottom = cursor + ROW_GAP / 2.;

    let mut elements = Vec::new();
    // 参与者分组的底色最先画
    for (index, (title, fill, members)) in sequence.boxes.iter().enumerate() {
        let (Some(low), Some(high)) = (members.iter().min(), members.iter().max()) else {
            continue;
        };
        let left = centers[*low] - sizes[*low].x / 2. - BOX_PADDING;
        let right = centers[*high] + sizes[*high].x / 2. + BOX_PADDING;
        let title_height = if title.is_empty() { 0. } else { text_size(title, TEXT_SIZE).y + BOX_PADDING };
        let mut area = next(Kind::Rectangle, format!("box-{index}"));
        (area.x, area.y, area.width, area.height) = (left, -BOX_PADDING - title_height, right - left, bottom + header + BOX_PADDING * 2. + title_height);
        if let Some(fill) = fill {
            area.style.background = Some(*fill);
            area.style.fill = FillStyle::Solid;
        }
        area.style.stroke = BLOCK_STROKE;
        elements.push(area);
        if !title.is_empty() {
            let size = text_size(title, TEXT_SIZE);
            let mut words = next(Kind::Text, format!("box-{index}-title"));
            words.text = title.clone();
            words.style.font_size = TEXT_SIZE;
            (words.x, words.y, words.width, words.height) = ((left + right) / 2. - size.x / 2., -title_height, size.x, size.y);
            elements.push(words);
        }
    }

    // 框：底色的 rect 先画，loop 这些的框线在消息下面，标签在上面
    let mut frames = Vec::new();
    let mut labels = Vec::new();
    let everything = (centers[0] - sizes[0].x / 2., centers[count - 1] + sizes[count - 1].x / 2.);
    for (index, (block, end, inner)) in closed.iter().enumerate() {
        let group = vec![format!("block-{index}-group")];
        let (left, right) = if block.left <= block.right { (block.left, block.right) } else { everything };
        let pad = BLOCK_PADDING + BLOCK_NEST * *inner as f32;
        let (left, right) = (left - pad, right + pad);
        let mut frame = next(Kind::Rectangle, format!("block-{index}"));
        (frame.x, frame.y, frame.width, frame.height) = (left, block.top, right - left, end - block.top);
        frame.groups = group.clone();
        if block.kind == "rect" {
            frame.style.background = Some(block.fill.unwrap_or(ACTIVATION_FILL));
            frame.style.fill = FillStyle::Solid;
            frame.style.stroke = block.fill.unwrap_or(ACTIVATION_FILL);
            frames.insert(0, frame);
            continue;
        }
        frame.style.stroke = BLOCK_STROKE;
        frames.push(frame);
        // 左上角的标签块写 loop、alt，旁边写条件
        let kind = text_size(&block.kind, TEXT_SIZE);
        let mut tab = next(Kind::Rectangle, format!("block-{index}-kind"));
        (tab.x, tab.y, tab.width, tab.height) = (left, block.top, kind.x + crate::whiteboard::core::layout::PADDING * 2. + 2., kind.y + BLOCK_TAB_PADDING * 2.);
        tab.text = block.kind.clone();
        tab.style.font_size = TEXT_SIZE;
        tab.style.background = Some(ACTIVATION_FILL);
        tab.style.fill = FillStyle::Solid;
        tab.style.stroke = BLOCK_STROKE;
        tab.groups = group.clone();
        let tab_right = tab.x + tab.width;
        labels.push(tab);
        if !block.text.is_empty() {
            let size = text_size(&format!("[{}]", block.text), TEXT_SIZE);
            let mut words = next(Kind::Text, format!("block-{index}-text"));
            words.text = format!("[{}]", block.text);
            words.style.font_size = TEXT_SIZE;
            (words.x, words.y, words.width, words.height) = (tab_right + BLOCK_TAB_PADDING * 2., block.top + BLOCK_TAB_PADDING, size.x, size.y);
            words.groups = group.clone();
            labels.push(words);
        }
        for (part, (y, text)) in block.sections.iter().enumerate() {
            let mut divider = next(Kind::Line, format!("block-{index}-divider-{part}"));
            divider.set_absolute_points(&[vec2(left, *y), vec2(right, *y)]);
            divider.style.stroke = BLOCK_STROKE;
            divider.style.stroke_style = StrokeStyle::Dashed;
            divider.style.arrow = ArrowKind::Straight;
            divider.groups = group.clone();
            labels.push(divider);
            if !text.is_empty() {
                let content = format!("[{text}]");
                let size = text_size(&content, TEXT_SIZE);
                let mut words = next(Kind::Text, format!("block-{index}-section-{part}"));
                words.text = content;
                words.style.font_size = TEXT_SIZE;
                (words.x, words.y, words.width, words.height) = ((left + right) / 2. - size.x / 2., y + BLOCK_TAB_PADDING, size.x, size.y);
                words.groups = group.clone();
                labels.push(words);
            }
        }
    }
    elements.extend(frames);

    // 参与者：头、生命线、激活条、脚一组
    for (index, participant) in sequence.participants.iter().enumerate() {
        let group = vec![format!("participant-{index}-group")];
        let center = centers[index];
        let mut column = Vec::new();
        let mut lifeline = next(Kind::Line, format!("participant-{index}-line"));
        lifeline.set_absolute_points(&[vec2(center, header), vec2(center, bottom)]);
        lifeline.style.stroke_style = StrokeStyle::Dashed;
        lifeline.style.stroke_width = lifeline.style.stroke_width.min(1.);
        lifeline.style.arrow = ArrowKind::Straight;
        column.push(lifeline);
        for &(who, depth, begin, end) in activations.iter().filter(|(who, ..)| *who == index) {
            let mut bar = next(Kind::Rectangle, format!("participant-{who}-active-{depth}-{}", begin as i32));
            let x = center + depth as f32 * ACTIVATION_SHIFT - ACTIVATION_WIDTH / 2.;
            (bar.x, bar.y, bar.width, bar.height) = (x, begin, ACTIVATION_WIDTH, (end - begin).max(ACTIVATION_WIDTH));
            bar.style.background = Some(ACTIVATION_FILL);
            bar.style.fill = FillStyle::Solid;
            column.push(bar);
        }
        for (top, suffix) in [(0., "head"), (bottom, "foot")] {
            column.extend(participant_parts(participant, &format!("participant-{index}-{suffix}"), center, top, sizes[index], header, &text_size, &mut next));
        }
        for part in &mut column {
            part.groups = group.clone();
        }
        elements.extend(column);
    }
    elements.extend(messages);
    elements.extend(notes);
    elements.extend(labels);
    elements
}

/// 一个参与者的头或者脚：方框里写名字；actor 是一个小人，名字写在下面。
#[allow(clippy::too_many_arguments)]
fn participant_parts(
    participant: &Participant,
    id: &str,
    center: f32,
    top: f32,
    size: Vec2,
    header: f32,
    text_size: &dyn Fn(&str, f32) -> Vec2,
    next: &mut dyn FnMut(Kind, String) -> Element,
) -> Vec<Element> {
    if !participant.actor {
        let mut head = next(Kind::Rectangle, id.to_string());
        (head.x, head.y, head.width, head.height) = (center - size.x / 2., top, size.x, header);
        head.text = participant.label.clone();
        head.style.font_size = HEAD_SIZE;
        return vec![head];
    }
    // 小人在这一格里靠下，名字贴着格子底边
    let label = text_size(&participant.label, HEAD_SIZE);
    let figure_top = top + header - label.y - FIGURE_LABEL_GAP - FIGURE_LEG - FIGURE_BODY - FIGURE_HEAD;
    let mut parts = Vec::new();
    let mut head = next(Kind::Ellipse, format!("{id}-figure"));
    (head.x, head.y, head.width, head.height) = (center - FIGURE_HEAD / 2., figure_top, FIGURE_HEAD, FIGURE_HEAD);
    parts.push(head);
    let neck = figure_top + FIGURE_HEAD;
    let hip = neck + FIGURE_BODY;
    let strokes = [
        (vec2(center, neck), vec2(center, hip)),
        (vec2(center - FIGURE_ARM, neck + FIGURE_BODY / 3.), vec2(center + FIGURE_ARM, neck + FIGURE_BODY / 3.)),
        (vec2(center, hip), vec2(center - FIGURE_LEG * 0.8, hip + FIGURE_LEG)),
        (vec2(center, hip), vec2(center + FIGURE_LEG * 0.8, hip + FIGURE_LEG)),
    ];
    for (part, (from, to)) in strokes.into_iter().enumerate() {
        let mut stroke = next(Kind::Line, format!("{id}-stroke-{part}"));
        stroke.set_absolute_points(&[from, to]);
        stroke.style.arrow = ArrowKind::Straight;
        parts.push(stroke);
    }
    let mut name = next(Kind::Text, id.to_string());
    name.text = participant.label.clone();
    name.style.font_size = HEAD_SIZE;
    (name.x, name.y, name.width, name.height) = (center - label.x / 2., hip + FIGURE_LEG + FIGURE_LABEL_GAP, label.x, label.y);
    parts.push(name);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::layout::tests::measure;

    const SAMPLE: &str = "sequenceDiagram
    autonumber
    participant A as Alice
    actor B as Bob
    A->>+B: Hello Bob<br>how are you?
    B-->>-A: Fine
    loop Every minute
        A-)C: ping
    end
    alt ok
        C->>A: fine
    else bad
        C-xA: lost
    end
    Note over A,B: done
    Note right of C: thinking
    A->>A: self check
    activate C
    C->>B: hi
    deactivate C
";

    #[test]
    fn messages_participants_notes_and_blocks_are_read() {
        assert!(is_sequence(SAMPLE));
        let sequence = parse(SAMPLE);
        assert!(sequence.autonumber);
        let names: Vec<(&str, &str, bool)> =
            sequence.participants.iter().map(|participant| (participant.id.as_str(), participant.label.as_str(), participant.actor)).collect();
        assert_eq!(names, vec![("A", "Alice", false), ("B", "Bob", true), ("C", "C", false)]);
        let messages: Vec<(usize, usize, Line, &str, bool, bool)> = sequence
            .events
            .iter()
            .filter_map(|event| match event {
                Event::Message { from, to, line, text, activate, deactivate } => Some((*from, *to, *line, text.as_str(), *activate, *deactivate)),
                _ => None,
            })
            .collect();
        assert_eq!(messages.len(), 7);
        assert_eq!(messages[0], (0, 1, Line { dashed: false, start: None, end: Some(Head::Triangle) }, "Hello Bob\nhow are you?", true, false));
        assert_eq!(messages[1].2, Line { dashed: true, start: None, end: Some(Head::Triangle) });
        assert!(messages[1].5);
        // 异步是开口箭头，丢失的消息是一道横杠
        assert_eq!(messages[2].2.end, Some(Head::Arrow));
        assert_eq!(messages[4].2.end, Some(Head::Bar));
        let opens = sequence.events.iter().filter(|event| matches!(event, Event::Open { .. })).count();
        let closes = sequence.events.iter().filter(|event| matches!(event, Event::Close)).count();
        let sections = sequence.events.iter().filter(|event| matches!(event, Event::Section { .. })).count();
        assert_eq!((opens, closes, sections), (2, 2, 1));
        assert!(sequence.events.contains(&Event::Note { place: Place::Over, first: 0, last: 1, text: "done".into() }));
    }

    #[test]
    fn the_diagram_is_laid_out_in_columns_and_rows() {
        let sequence = parse(SAMPLE);
        let elements = elements(&sequence, Style::default(), measure);
        let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("{id}"));
        // 参与者从左到右，头、生命线、脚一组
        let (a, c) = (find("participant-0-head"), find("participant-2-head"));
        assert!(a.center().x < c.center().x && a.text == "Alice");
        let line = find("participant-0-line");
        assert!(line.groups == a.groups && find("participant-0-foot").groups == a.groups && !a.groups.is_empty());
        assert!(find("participant-0-foot").y > line.bounds().y);
        // actor 是小人，名字写在下面
        assert_eq!(find("participant-1-head-figure").kind, Kind::Ellipse);
        assert_eq!(find("participant-1-head").text, "Bob");
        // 消息一行比一行低，横着连在两条生命线（或激活条）之间，字在箭头上面，和箭头一组
        let arrows: Vec<&Element> = elements.iter().filter(|element| element.id.starts_with("message-") && element.kind.is_linear()).collect();
        assert_eq!(arrows.len(), 7);
        let rows: Vec<f32> = arrows.iter().map(|arrow| arrow.absolute_points()[0].y).collect();
        assert!(rows.windows(2).all(|pair| pair[0] < pair[1]), "{rows:?}");
        let first = arrows[0].absolute_points();
        assert!((first[0].x - a.center().x).abs() < 1. && first[1].x < find("participant-1-line").bounds().x);
        let hello = find("message-0-text");
        assert!(hello.bounds().bottom() <= first[0].y && hello.groups == arrows[0].groups);
        // 自己发给自己是往右绕回来的一道弯
        assert!(arrows.iter().any(|arrow| arrow.style.arrow == ArrowKind::Curve && arrow.absolute_points().len() == 3));
        // 激活条在 Bob 的生命线上，从第一条消息到第二条
        let bar = elements.iter().find(|element| element.id.starts_with("participant-1-active")).unwrap();
        assert!((bar.y - first[0].y).abs() < 1. && (bar.bounds().bottom() - arrows[1].absolute_points()[0].y).abs() < 1.);
        // loop 的框包住里面的消息，标签写 loop 和条件
        let block = find("block-0");
        assert!(block.bounds().contains_rect(arrows[2].bounds()));
        assert_eq!(find("block-0-kind").text, "loop");
        assert_eq!(find("block-0-text").text, "[Every minute]");
        // alt 里 else 画一道虚线
        assert_eq!(find("block-1-divider-0").style.stroke_style, StrokeStyle::Dashed);
        // over 两个参与者的注释横跨两条生命线
        let note = elements.iter().find(|element| element.text == "done").unwrap();
        assert!(note.x < a.center().x && note.bounds().right() > find("participant-1-line").bounds().x);
        // 自动编号
        assert_eq!(find("message-0-number").text, "1");
    }

    #[test]
    fn boxes_and_colored_rects_are_backgrounds() {
        let sequence = parse("sequenceDiagram\n  box Aqua Front\n    participant A\n    participant B\n  end\n  participant C\n  rect rgb(200, 150, 255)\n    A->>C: x\n  end\n");
        assert_eq!(sequence.boxes, vec![("Front".to_string(), Some(Color(0, 255, 255)), vec![0, 1])]);
        let elements = elements(&sequence, Style::default(), measure);
        let area = elements.iter().find(|element| element.id == "box-0").unwrap();
        assert_eq!(area.style.background, Some(Color(0, 255, 255)));
        let rect = elements.iter().find(|element| element.id == "block-0").unwrap();
        assert_eq!(rect.style.background, Some(Color(200, 150, 255)));
        // 底色在消息下面
        let position = |id: &str| elements.iter().position(|element| element.id == id).unwrap();
        assert!(position("block-0") < position("message-1"));
    }
}
