//! 导入 Mermaid 图表（移植自 LogeaseTools 白板插件）。
//! 流程图、状态图、类图由 Plume 正文同一个引擎 `mermaid-svg` 解析，转成画布上能继续编辑的图形：
//! 节点是带文字的形状，连线连在节点上，子图、命名空间、复合状态是画框；位置由 flow.rs 按白板的字号重新排。
//! 类图的类是分了栏的框，状态图的起点、终点、分叉、选择按 Mermaid 的样子画。
//! ER 图（er.rs）、时序图（sequence.rs）、甘特图（gantt.rs）、象限图（quadrant.rs）、时间线（timeline.rs）
//! 自己解析和排版。其他类型的图（饼图、思维导图等）用 `mermaid-svg` 画成一张矢量图放进来。

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use mermaid_svg::ast::{
    ClassDiagram, ClassRelationKind, EdgeHead, EdgeLine, FlowDirection, FlowchartDiagram, MemberKind,
    NodeShape, NotePosition, StateDiagram, StateKind, Visibility,
};

use crate::whiteboard::core::layout::{self, Measure};
use crate::whiteboard::core::model::{
    ArrowKind, Bind, Color, Element, FRAME_LABEL_HEIGHT, FRAME_LABEL_SIZE, FillStyle, Head, Kind, Picture, Rect, StrokeStyle, Style, Vec2,
    vec2,
};
use crate::whiteboard::core::route;
use crate::whiteboard::render::picture::SVG_MIME;

use flow::End;

pub mod er;
pub mod flow;
pub mod gantt;
pub mod quadrant;
pub mod sequence;
pub mod timeline;

const EDGE_WIDTH: f32 = 1.5;
const THICK_EDGE_WIDTH: f32 = 4.;
const NODE_FONT_SIZE: f32 = 16.;
/// 节点里的文字超过这个宽度就换行
const NODE_TEXT_WIDTH: f32 = 220.;
const NODE_PADDING: f32 = 22.;
const NODE_MIN_HEIGHT: f32 = 44.;
/// 菱形和椭圆里能写字的宽度占外接框的比例，以及它们最扁能到多少
const ROUND_TEXT_RATIO: f32 = 0.6;
const ROUND_MIN_ASPECT: f32 = 0.55;
/// 连线上的字比节点里的小一点
const EDGE_LABEL_RATIO: f32 = 0.85;
/// 线上的字和别的节点、别的字至少隔这么远
const LABEL_CLEARANCE: f32 = 4.;
/// 分了栏的框（类图的类）：栏里的字号、上下边距、左右边距、最窄多宽；类的注解（«interface»）比名字小一点
const SECTION_SIZE: f32 = 14.;
const SECTION_PADDING: f32 = 8.;
const SECTION_SIDE: f32 = 12.;
const SECTION_MIN_WIDTH: f32 = 100.;
const ANNOTATION_RATIO: f32 = 0.8;
/// 状态图的起点（实心圆）、终点（圆圈里一个实心圆）、选择（小菱形）、分叉汇合（实心横条）
const START_SIZE: f32 = 20.;
const END_SIZE: f32 = 24.;
const END_DOT_INSET: f32 = 6.;
const CHOICE_SIZE: f32 = 32.;
const FORK_LENGTH: f32 = 80.;
const FORK_THICKNESS: f32 = 8.;
/// 注释放在旁边，离开这么远；浅黄色和 Excalidraw 调色板里的一样
const NOTE_GAP: f32 = 24.;
const NOTE_PADDING: f32 = 10.;
/// 注释一行最宽这么宽，再长的折行
const NOTE_TEXT_WIDTH: f32 = 260.;
/// 注释旁边有线穿过时，每次往外挪这么多，最多挪 NOTE_TRIES 次
const NOTE_STEP: f32 = 20.;
const NOTE_TRIES: usize = 12;
/// 换到另一边算挪了这么多步
const NOTE_SWITCH: usize = 3;
const NOTE_FILL: Color = Color(0xff, 0xf3, 0xbf);
/// 类图的关系线拐进类之前至少走这么长的直线，放得下菱形、三角；自己连自己的线往外伸多远
const CLASS_END_ROOM: f32 = 40.;
const LOOP_REACH: f32 = 40.;
/// 类图关系两头的数量（1、0..*）：离端点留出标记的长度，离线隔一点
const CARDINALITY_ALONG: f32 = 20.;
const CARDINALITY_GAP: f32 = 6.;

// ---- 中间图：引擎无关的节点、连线、画框 ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GraphKind {
    Flowchart,
    State,
    Class,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Rect,
    /// 圆角矩形（流程图的圆角、体育场形，状态图的状态）
    Round,
    Diamond,
    Circle,
    /// 状态图的分叉、汇合
    ForkJoin,
    /// 状态图的起点、终点、选择
    Start,
    End,
    Choice,
}

#[derive(Clone, Debug)]
struct Node {
    id: String,
    shape: Shape,
    /// 写的字，换行已经换成 \n
    label: String,
    /// 分了栏的框：标题几行、下面每栏几行（类图的类）
    sections: Option<(Vec<String>, Vec<Vec<String>>)>,
    style: NodeStyle,
}

#[derive(Clone, Debug, Default)]
struct Edge {
    from: String,
    to: String,
    label: Option<String>,
    /// 类图关系两头的数量
    start_label: Option<String>,
    end_label: Option<String>,
    start_head: Option<Head>,
    end_head: Option<Head>,
    dashed: bool,
    thick: bool,
    /// `~~~`：只管排版，不画
    invisible: bool,
    stroke: Option<String>,
    stroke_width: Option<f32>,
    label_color: Option<String>,
}

#[derive(Clone, Debug)]
struct Group {
    id: String,
    label: String,
    /// 包含的全部节点（连同里层画框里的）
    nodes: Vec<String>,
    /// 流程图的子图里写的 direction
    direction: Option<flow::Direction>,
    style: NodeStyle,
    /// 状态图里并行的几块：排版时各自聚在一起，但不画框
    frame: bool,
}

#[derive(Clone, Debug)]
struct Graph {
    kind: GraphKind,
    direction: flow::Direction,
    /// 按图里写的先后
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    groups: Vec<Group>,
    /// 类图的注释：说的是哪个类（单独一个的没有）、写的字
    class_notes: Vec<(Option<String>, String)>,
    /// 状态图的注释：说的是哪个状态、写的字、写在左边
    state_notes: Vec<(String, String, bool)>,
}

// ---- 样式 ----

/// classDef、style 里写的颜色、线宽、虚线、字色。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct NodeStyle {
    pub fill: Option<String>,
    pub stroke: Option<String>,
    pub stroke_width: Option<f32>,
    pub stroke_dasharray: Option<String>,
    pub text_color: Option<String>,
}

impl NodeStyle {
    /// 一条样式（键、值）写进来：写了的项盖住原来的，没写的不动。
    fn set(&mut self, key: &str, value: &str) {
        let value = value.trim().trim_end_matches(';').trim().trim_end_matches("!important").trim();
        if value.is_empty() {
            return;
        }
        match key.trim() {
            "fill" => self.fill = Some(value.to_string()),
            "stroke" => self.stroke = Some(value.to_string()),
            "stroke-width" => self.stroke_width = value.trim_end_matches("px").trim().parse().ok().or(self.stroke_width),
            "stroke-dasharray" => self.stroke_dasharray = Some(value.to_string()),
            "color" => self.text_color = Some(value.to_string()),
            _ => {}
        }
    }

    /// `mermaid-svg` 解析出的一组样式依次叠上来。
    fn extend(&mut self, pairs: &[(String, String)]) {
        for (key, value) in pairs {
            self.set(key, value);
        }
    }
}

/// classDef 默认样式、分给它的样式类、直接写的 style 依次叠成一个节点的样式。
fn resolve_style(defs: &HashMap<String, Vec<(String, String)>>, classes: &[String], direct: &[(String, String)]) -> NodeStyle {
    let mut style = NodeStyle::default();
    for class in std::iter::once("default").chain(classes.iter().map(String::as_str)) {
        if let Some(pairs) = defs.get(class) {
            style.extend(pairs);
        }
    }
    style.extend(direct);
    style
}

/// classDef 和 style 里写的颜色、线宽、虚线。
pub(crate) fn apply_style(element: &mut Element, source: &NodeStyle) {
    let color = |value: &Option<String>| value.as_deref().and_then(|value| Color::parse(value.trim()));
    if let Some(fill) = color(&source.fill) {
        element.style.background = Some(fill);
        element.style.fill = FillStyle::Solid;
    }
    if let Some(stroke) = color(&source.stroke) {
        element.style.stroke = stroke;
    }
    if let Some(width) = source.stroke_width {
        element.style.stroke_width = width.clamp(0.5, 8.);
    }
    if source.stroke_dasharray.as_deref().is_some_and(|dash| !dash.trim().is_empty() && dash.trim() != "0") {
        element.style.stroke_style = StrokeStyle::Dashed;
    }
    element.text_color = color(&source.text_color).filter(|text| *text != element.style.stroke);
}

/// style、classDef 写的一串样式（fill:#f9f,stroke:#333,stroke-width:2px,color:#000,stroke-dasharray: 5 5）。
fn add_style(style: &mut NodeStyle, spec: &str) {
    for part in spec.split(',') {
        if let Some((key, value)) = part.split_once(':') {
            style.set(key, value);
        }
    }
}

/// 逗号分开的几个名字。
fn names(list: &str) -> Vec<String> {
    list.split(',').map(|name| name.trim().trim_matches('"').to_string()).filter(|name| !name.is_empty()).collect()
}

/// ER 图里写的样式：classDef 定义的样式类，分给节点的样式类（class A,B 名字、cssClass "A,B" 名字、
/// 节点后面的 :::名字），style 直接写给节点的。ER 图是自己解析的，在这里读。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Styles {
    /// 样式类的名字、写的样式
    classes: Vec<(String, String)>,
    /// 节点、分给它的样式类
    assigned: Vec<(String, String)>,
    /// 节点、直接写给它的样式
    direct: Vec<(String, String)>,
}

impl Styles {
    /// 是样式语句就记下来，返回 true（写了一半的也算，不再当成别的）。
    /// `class A,B 名字` 只在 ER 图里是分样式类，类图里 class 是声明一个类。
    pub(crate) fn read(&mut self, line: &str, class_assigns: bool) -> bool {
        let line = line.trim();
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let (first, second) = rest.split_once(char::is_whitespace).map_or((rest, ""), |(first, second)| (first, second.trim()));
        match word.to_ascii_lowercase().as_str() {
            "style" => {
                for id in names(first) {
                    self.direct.push((id, second.to_string()));
                }
            }
            "classdef" => {
                for name in names(first) {
                    self.classes.push((name, second.to_string()));
                }
            }
            "cssclass" => {
                // cssClass "A,B" 名字
                let (ids, class) = rest.strip_prefix('"').and_then(|rest| rest.split_once('"')).unwrap_or((first, second));
                for id in names(ids) {
                    self.assign(&id, class);
                }
            }
            "class" if class_assigns => {
                for id in names(first) {
                    self.assign(&id, second);
                }
            }
            _ => return false,
        }
        true
    }

    /// 把样式类分给一个节点。
    pub(crate) fn assign(&mut self, id: &str, class: &str) {
        let class = class.trim();
        if !id.is_empty() && !class.is_empty() {
            self.assigned.push((id.to_string(), class.to_string()));
        }
    }

    /// 一个节点最后的样式：在 base 上依次叠 classDef default、分给它的样式类、style 写的。都没写时是 None。
    pub(crate) fn of(&self, id: &str, base: &NodeStyle) -> Option<NodeStyle> {
        let mut classes = vec!["default"];
        classes.extend(self.assigned.iter().filter(|(node, _)| node == id).map(|(_, class)| class.as_str()));
        let mut specs: Vec<&str> = classes
            .iter()
            .flat_map(|class| self.classes.iter().filter(move |(name, _)| name == class).map(|(_, spec)| spec.as_str()))
            .collect();
        specs.extend(self.direct.iter().filter(|(node, _)| node == id).map(|(_, spec)| spec.as_str()));
        if specs.is_empty() {
            return None;
        }
        let mut style = base.clone();
        for spec in specs {
            add_style(&mut style, spec);
        }
        Some(style)
    }
}

// ---- 配置与文字 ----

/// 配置里某一项的值：'key': 'value'、"key": value、key: value 都认。
pub(crate) fn setting(config: &str, key: &str) -> Option<String> {
    let rest = &config[config.find(key)? + key.len()..];
    let rest = rest.trim_start_matches(['"', '\'']).trim_start().strip_prefix(':')?.trim_start();
    let quoted = rest.starts_with(['"', '\'']);
    let rest = rest.trim_start_matches(['"', '\'']);
    let end = if quoted { rest.find(['"', '\''])? } else { rest.find([',', '}', '\n', '\r']).unwrap_or(rest.len()) };
    Some(rest[..end].trim().to_string())
}

/// 把配置从正文里拿出来：开头 --- 包着的 front matter，和 %%{init: ...}%% 指令（可以写成好几行）。
/// 返回（正文，配置原文）。
pub(crate) fn split_config(source: &str) -> (String, String) {
    let lines: Vec<&str> = source.lines().collect();
    let mut front = None;
    if let Some(first) = lines.iter().position(|line| !line.trim().is_empty())
        && lines[first].trim() == "---"
        && let Some(end) = lines[first + 1..].iter().position(|line| line.trim() == "---")
    {
        front = Some(first..=first + 1 + end);
    }
    let (mut body, mut config) = (String::new(), String::new());
    let mut directive = false;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let configured = front.as_ref().is_some_and(|range| range.contains(&index));
        if configured || directive || trimmed.starts_with("%%{") {
            if !configured {
                directive = !trimmed.ends_with("}%%");
            }
            config.push_str(line);
            config.push('\n');
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    (body, config)
}

/// <br>、<br/>、<BR /> 这些写法换成换行，换行两边的空格去掉。
fn line_breaks(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        result.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let after = tail
            .get(..2)
            .filter(|name| name.eq_ignore_ascii_case("br"))
            .map(|_| tail[2..].trim_start())
            .map(|tag| tag.strip_prefix('/').unwrap_or(tag).trim_start())
            .and_then(|tag| tag.strip_prefix('>'));
        match after {
            Some(after) => {
                result.truncate(result.trim_end_matches(' ').len());
                result.push('\n');
                rest = after.trim_start_matches(' ');
            }
            None => {
                result.push('<');
                rest = tail;
            }
        }
    }
    result.push_str(rest);
    result
}

/// 图里写的字变成画布上的字：`\n` 和 <br> 是换行，Markdown 字符串（"`**粗体**`"）去掉记号，
/// Mermaid 的实体（#quot;、#35;）还原成字符。
fn plain(text: &str) -> String {
    let text = text.trim();
    let text = match text.strip_prefix('`').and_then(|inner| inner.strip_suffix('`')) {
        Some(inner) => inner.replace("**", "").replace("__", ""),
        None => text.to_string(),
    };
    let text = entities(&text.replace("\\n", "\n"));
    line_breaks(&text).lines().map(str::trim).collect::<Vec<_>>().join("\n")
}

/// Mermaid 的实体写法还原成字符：#quot; #amp; #lt; #gt; #35; #x2665; 这些。认不出的原样留着。
fn entities(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('#') {
        result.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let decoded = tail.find(';').filter(|end| *end <= 8).and_then(|end| {
            let name = &tail[..end];
            let character = match name {
                "quot" => Some('"'),
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "nbsp" => Some('\u{a0}'),
                _ => match name.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok().and_then(char::from_u32),
                    None => name.parse::<u32>().ok().and_then(char::from_u32),
                },
            };
            character.map(|character| (character, end))
        });
        match decoded {
            Some((character, end)) => {
                result.push(character);
                rest = &tail[end + 1..];
            }
            None => {
                result.push('#');
                rest = tail;
            }
        }
    }
    result.push_str(rest);
    result
}

/// 类型参数 `List~int~` 写成 `List<int>`，里层的先换。
fn generics(text: &str) -> String {
    let mut text = text.to_string();
    loop {
        let tildes: Vec<usize> = text.match_indices('~').map(|(at, _)| at).collect();
        let Some((open, close)) = tildes.windows(2).filter(|pair| pair[1] > pair[0] + 1).map(|pair| (pair[0], pair[1])).next_back() else {
            return text;
        };
        text = format!("{}<{}>{}", &text[..open], &text[open + 1..close], &text[close + 1..]);
    }
}

/// 类的注解：«interface»、<<abstract>> 这样的一行。
fn is_annotation(line: &str) -> bool {
    let line = line.trim();
    (line.starts_with("<<") && line.ends_with(">>")) || (line.starts_with('«') && line.ends_with('»'))
}

/// 注释框的大小：按写的换行分行，一行太长时折行。宽度多留一点，量字的误差不会让刚好放得下的一行折下去。
fn fit_note(note: &mut Element, measure: Measure) {
    let widest = note.text.lines().map(|line| measure(line, note.style.font_size, note.style.font).0).fold(0., f32::max);
    note.width = widest.min(NOTE_TEXT_WIDTH) + NOTE_PADDING * 2. + 1.;
    note.height = layout::needed_height(note, measure);
}

/// 两个矩形相对的两条边的中点：左右离得远就用左右两边，否则用上下两边。
fn facing_sides(start: Rect, end: Rect) -> (Vec2, Vec2) {
    let (a, b) = (start.center(), end.center());
    let gap_x = (b.x - a.x).abs() - (start.w + end.w) / 2.;
    let gap_y = (b.y - a.y).abs() - (start.h + end.h) / 2.;
    if gap_x >= gap_y {
        let sign = if b.x >= a.x { 1. } else { -1. };
        (vec2(a.x + sign * start.w / 2., a.y), vec2(b.x - sign * end.w / 2., b.y))
    } else {
        let sign = if b.y >= a.y { 1. } else { -1. };
        (vec2(a.x, a.y + sign * start.h / 2.), vec2(b.x, b.y - sign * end.h / 2.))
    }
}

/// 线从 before 走到形状外接框上的 tip，再往里走到形状真正的边上。
fn onto_outline(shape: &Element, tip: Vec2, before: Vec2) -> Vec2 {
    let toward = tip - before;
    let length = toward.length();
    if !matches!(shape.kind, Kind::Diamond | Kind::Ellipse) || length <= 0. {
        return tip;
    }
    let (toward, origin) = (toward * (1. / length), vec2(shape.x, shape.y));
    let outline = shape.outline();
    let cross = |a: Vec2, b: Vec2| a.x * b.y - a.y * b.x;
    let reach = (0..outline.len())
        .filter_map(|index| {
            let (start, end) = (origin + outline[index], origin + outline[(index + 1) % outline.len()]);
            let (side, to) = (end - start, start - tip);
            let turn = cross(toward, side);
            let (ahead, part) = (cross(to, side) / turn, cross(to, toward) / turn);
            (turn.abs() > 0.001 && ahead >= 0. && (0. ..=1.).contains(&part)).then_some(ahead)
        })
        .reduce(f32::min);
    tip + toward * reach.unwrap_or(0.)
}

fn direction(direction: FlowDirection) -> flow::Direction {
    match direction {
        FlowDirection::BottomTop => flow::Direction::Up,
        FlowDirection::LeftRight => flow::Direction::Right,
        FlowDirection::RightLeft => flow::Direction::Left,
        _ => flow::Direction::Down,
    }
}

// ---- 从 mermaid-svg 的语法树读出中间图 ----

fn from_flowchart(d: &FlowchartDiagram) -> Graph {
    let nodes = d
        .nodes
        .iter()
        .map(|node| Node {
            id: node.id.clone(),
            shape: match node.shape {
                NodeShape::Round | NodeShape::Stadium => Shape::Round,
                NodeShape::Rhombus => Shape::Diamond,
                NodeShape::Circle | NodeShape::DoubleCircle | NodeShape::FilledCircle | NodeShape::CrossedCircle => Shape::Circle,
                _ => Shape::Rect,
            },
            label: plain(&node.text),
            sections: None,
            style: resolve_style(&d.class_defs, &node.classes, &node.style),
        })
        .collect();
    let head = |head: EdgeHead| match head {
        EdgeHead::Arrow => Some(Head::Arrow),
        EdgeHead::Circle => Some(Head::Circle),
        EdgeHead::Cross => Some(Head::Bar),
        _ => None,
    };
    let edges = d
        .edges
        .iter()
        .enumerate()
        .map(|(index, edge)| {
            let mut style = NodeStyle::default();
            style.extend(&d.link_style_default);
            if let Some(own) = d.edge_styles.get(&index) {
                style.extend(own);
            }
            Edge {
                from: edge.from.clone(),
                to: edge.to.clone(),
                label: edge.label.as_deref().map(plain).filter(|label| !label.trim().is_empty()),
                start_head: head(edge.tail),
                end_head: head(edge.head),
                dashed: edge.line == EdgeLine::Dotted,
                thick: edge.line == EdgeLine::Thick,
                invisible: edge.line == EdgeLine::Invisible,
                stroke: style.stroke,
                stroke_width: style.stroke_width,
                label_color: style.text_color,
                ..Edge::default()
            }
        })
        .collect();
    // 子图包含的节点：连同里层子图的
    let index: HashMap<&str, usize> = d.subgraphs.iter().enumerate().map(|(i, sub)| (sub.id.as_str(), i)).collect();
    fn members(at: usize, d: &FlowchartDiagram, index: &HashMap<&str, usize>, depth: usize, out: &mut Vec<String>) {
        let sub = &d.subgraphs[at];
        out.extend(sub.node_ids.iter().cloned());
        if depth < 32 {
            for child in &sub.child_subgraph_ids {
                if let Some(&child) = index.get(child.as_str()) {
                    members(child, d, index, depth + 1, out);
                }
            }
        }
    }
    let groups = d
        .subgraphs
        .iter()
        .enumerate()
        .map(|(at, sub)| {
            let mut nodes = Vec::new();
            members(at, d, &index, 0, &mut nodes);
            Group {
                id: sub.id.clone(),
                label: plain(if sub.label.is_empty() { &sub.id } else { &sub.label }),
                nodes,
                direction: sub.direction.map(direction),
                style: resolve_style(&d.class_defs, &sub.classes, &sub.style),
                frame: true,
            }
        })
        .collect();
    Graph {
        kind: GraphKind::Flowchart,
        direction: direction(d.direction),
        nodes,
        edges,
        groups,
        class_notes: Vec::new(),
        state_notes: Vec::new(),
    }
}

fn from_state(d: &StateDiagram) -> Graph {
    let composite: HashMap<&str, usize> = d.composites.iter().enumerate().map(|(i, c)| (c.id.as_str(), i)).collect();
    let label_of = |id: &str| {
        d.states
            .iter()
            .find(|state| state.id == id)
            .map(|state| plain(if state.label.is_empty() { &state.id } else { &state.label }))
            .unwrap_or_else(|| id.to_string())
    };
    let nodes = d
        .states
        .iter()
        .filter(|state| !composite.contains_key(state.id.as_str()))
        .map(|state| {
            let (shape, label) = match state.kind {
                StateKind::Start => (Shape::Start, String::new()),
                StateKind::End => (Shape::End, String::new()),
                StateKind::Choice => (Shape::Choice, String::new()),
                StateKind::Fork | StateKind::Join => (Shape::ForkJoin, String::new()),
                StateKind::History { deep } => (Shape::Circle, if deep { "H*" } else { "H" }.to_string()),
                _ => (Shape::Round, label_of(&state.id)),
            };
            Node {
                id: state.id.clone(),
                shape,
                label,
                sections: None,
                style: resolve_style(&d.class_defs, &state.classes, &state.style),
            }
        })
        .collect();
    // 复合状态包含的状态：连同里层复合状态的
    fn members(at: usize, d: &StateDiagram, composite: &HashMap<&str, usize>, depth: usize, out: &mut Vec<String>) {
        for id in d.composites[at].regions.iter().flatten() {
            match composite.get(id.as_str()) {
                Some(&inner) if depth < 32 => members(inner, d, composite, depth + 1, out),
                Some(_) => {}
                None => out.push(id.clone()),
            }
        }
    }
    let mut groups = Vec::new();
    for (at, comp) in d.composites.iter().enumerate() {
        let mut nodes = Vec::new();
        members(at, d, &composite, 0, &mut nodes);
        let style = d
            .states
            .iter()
            .find(|state| state.id == comp.id)
            .map(|state| resolve_style(&d.class_defs, &state.classes, &state.style))
            .unwrap_or_default();
        groups.push(Group { id: comp.id.clone(), label: label_of(&comp.id), nodes, direction: None, style, frame: true });
        // 并行的几块各自聚在一起，不画框
        if comp.regions.len() > 1 {
            for (region, ids) in comp.regions.iter().enumerate() {
                let mut nodes = Vec::new();
                for id in ids {
                    match composite.get(id.as_str()) {
                        Some(&inner) => members(inner, d, &composite, 1, &mut nodes),
                        None => nodes.push(id.clone()),
                    }
                }
                groups.push(Group {
                    id: format!("{}-region-{region}", comp.id),
                    label: String::new(),
                    nodes,
                    direction: None,
                    style: NodeStyle::default(),
                    frame: false,
                });
            }
        }
    }
    let edges = d
        .transitions
        .iter()
        .map(|transition| Edge {
            from: transition.from.clone(),
            to: transition.to.clone(),
            label: transition.label.as_deref().map(plain).filter(|label| !label.trim().is_empty()),
            end_head: Some(Head::Arrow),
            ..Edge::default()
        })
        .collect();
    Graph {
        kind: GraphKind::State,
        direction: direction(d.direction),
        nodes,
        edges,
        groups,
        class_notes: Vec::new(),
        state_notes: d
            .notes
            .iter()
            .map(|note| (note.target.clone(), plain(&note.text), matches!(note.position, NotePosition::LeftOf)))
            .collect(),
    }
}

fn from_class(d: &ClassDiagram) -> Graph {
    let nodes = d
        .classes
        .iter()
        .map(|class| {
            let mut title = Vec::new();
            if let Some(stereotype) = class.stereotype.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let bare = stereotype.trim_start_matches("<<").trim_end_matches(">>").trim();
                title.push(format!("«{bare}»"));
            }
            let name = class.label.as_deref().map(plain).unwrap_or_else(|| class.name.clone());
            title.extend(generics(&name).lines().map(str::to_string));
            let section = |kind: MemberKind| -> Vec<String> {
                class
                    .members
                    .iter()
                    .filter(|member| member.kind == kind)
                    .map(|member| {
                        let visibility = match member.visibility {
                            Visibility::Public => "+",
                            Visibility::Private => "-",
                            Visibility::Protected => "#",
                            Visibility::Package => "~",
                            _ => "",
                        };
                        format!("{visibility}{}", generics(&plain(&member.text)))
                    })
                    .collect()
            };
            Node {
                id: class.name.clone(),
                shape: Shape::Rect,
                label: title.join("\n"),
                sections: Some((title, vec![section(MemberKind::Attribute), section(MemberKind::Method)])),
                style: resolve_style(&d.class_defs, &class.classes, &class.style),
            }
        })
        .collect();
    let mark = |kind: ClassRelationKind| match kind {
        ClassRelationKind::Inheritance | ClassRelationKind::Realization => Some(Head::TriangleOutline),
        ClassRelationKind::Composition => Some(Head::Diamond),
        ClassRelationKind::Aggregation => Some(Head::DiamondOutline),
        ClassRelationKind::Association | ClassRelationKind::Dependency => Some(Head::Arrow),
        _ => None,
    };
    let edges = d
        .relations
        .iter()
        .map(|relation| {
            // 标记默认在 to 那头，反着写（A <|-- B）的在 from 那头；两头都有标记的 to_kind 是 to 那头的
            let marked = mark(relation.kind);
            let (mut start_head, mut end_head) = if relation.reversed { (marked, None) } else { (None, marked) };
            if let Some(to_kind) = relation.to_kind {
                end_head = mark(to_kind);
            }
            if relation.lollipop_from {
                start_head = Some(Head::CircleOutline);
            }
            if relation.lollipop_to {
                end_head = Some(Head::CircleOutline);
            }
            Edge {
                from: relation.from.clone(),
                to: relation.to.clone(),
                label: relation.label.as_deref().map(plain).filter(|label| !label.trim().is_empty()),
                start_label: relation.from_card.as_deref().map(plain).filter(|label| !label.trim().is_empty()),
                end_label: relation.to_card.as_deref().map(plain).filter(|label| !label.trim().is_empty()),
                start_head,
                end_head,
                dashed: matches!(
                    relation.kind,
                    ClassRelationKind::LinkDashed | ClassRelationKind::Realization | ClassRelationKind::Dependency
                ),
                ..Edge::default()
            }
        })
        .collect();
    let groups = d
        .namespaces
        .iter()
        .map(|namespace| Group {
            id: namespace.name.clone(),
            label: namespace.label.as_deref().map(plain).unwrap_or_else(|| namespace.name.clone()),
            nodes: namespace.class_names.clone(),
            direction: None,
            style: NodeStyle::default(),
            frame: true,
        })
        .collect();
    Graph {
        kind: GraphKind::Class,
        direction: direction(d.direction),
        nodes,
        edges,
        groups,
        class_notes: d.notes.iter().map(|note| (note.target.clone(), plain(&note.text))).collect(),
        state_notes: Vec::new(),
    }
}

// ---- 读图 ----

/// 不用 `mermaid-svg`、自己解析和排版的图。
enum Own {
    Er(er::Er),
    Sequence(sequence::Sequence),
    Gantt(gantt::Gantt),
    Quadrant(quadrant::Quadrant),
    Timeline(timeline::Timeline),
}

impl Own {
    /// 读出东西来才算这种图，写了个开头的交给 `mermaid-svg` 去报错
    fn read(source: &str) -> Option<Own> {
        // 配置（front matter、%%{init}%%，可以写成好几行）不是正文，要用的图自己从配置里读
        let (body, config) = split_config(source);
        let own = if er::is_er(&body) {
            Own::Er(er::parse(&body))
        } else if sequence::is_sequence(&body) {
            Own::Sequence(sequence::parse(&body))
        } else if gantt::is_gantt(&body) {
            let mut gantt = gantt::parse(&body);
            gantt::configure(&mut gantt, &config);
            Own::Gantt(gantt)
        } else if quadrant::is_quadrant(&body) {
            let mut quadrant = quadrant::parse(&body);
            quadrant::configure(&mut quadrant, &config);
            Own::Quadrant(quadrant)
        } else if timeline::is_timeline(&body) {
            Own::Timeline(timeline::parse(source))
        } else {
            return None;
        };
        let filled = match &own {
            Own::Er(er) => !er.entities.is_empty(),
            Own::Sequence(sequence) => !sequence.participants.is_empty(),
            Own::Gantt(gantt) => !gantt.tasks.is_empty(),
            // 象限图只写了轴和象限也画得出来
            Own::Quadrant(quadrant) => {
                quadrant.names.iter().any(|name| !name.is_empty()) || !quadrant.points.is_empty() || !quadrant.x_axis.0.is_empty()
            }
            Own::Timeline(timeline) => !timeline.periods.is_empty() || !timeline.sections.is_empty(),
        };
        filled.then_some(own)
    }

    fn elements(&self, style: Style, measure: Measure) -> Vec<Element> {
        match self {
            Own::Er(er) => er::elements(er, style, measure),
            Own::Sequence(sequence) => sequence::elements(sequence, style, measure),
            Own::Gantt(gantt) => gantt::elements(gantt, style, measure),
            Own::Quadrant(quadrant) => quadrant::elements(quadrant, style, measure),
            Own::Timeline(timeline) => timeline::elements(timeline, style, measure),
        }
    }
}

/// 读好的一张图。
pub struct Diagram {
    /// 转不成图形的图画成的 SVG
    svg: String,
    width: f32,
    height: f32,
    graph: Option<Graph>,
    own: Option<Own>,
}

impl Diagram {
    /// 能不能转成可以编辑的图形。
    #[cfg(test)]
    pub fn editable(&self) -> bool {
        self.own.is_some() || self.graph.as_ref().is_some_and(|graph| !graph.nodes.is_empty())
    }

    /// 放进画布的元素：能编辑的图是一组图形，其他图是一张矢量图。
    pub fn to_elements(&self, style: Style, measure: Measure) -> Vec<Element> {
        match (&self.own, &self.graph) {
            (Some(own), _) => own.elements(style, measure),
            (None, Some(graph)) if !graph.nodes.is_empty() => elements(graph, style, measure),
            _ if self.svg.is_empty() => Vec::new(),
            _ => vec![picture_element(self)],
        }
    }
}

/// SVG 根元素上写的宽或高。
fn svg_size(svg: &str, name: &str) -> Option<f32> {
    let start = svg.find("<svg")?;
    let tag = &svg[start..start + svg[start..].find('>')?];
    let needle = format!(" {name}=\"");
    let at = tag.find(&needle)? + needle.len();
    tag[at..at + tag[at..].find('"')?].trim_end_matches("px").parse().ok()
}

/// 一张图最长多少个画布单位
const MAX_DIAGRAM_LENGTH: f32 = 1e6;

/// 把读好的图排成画布元素。排版遇到没料到的图可能 panic，接住当作画不出来，不能带着整个程序退出。
pub fn lay_out(diagram: &Diagram, style: Style) -> Result<Vec<Element>, String> {
    let failed = || "failed to lay out Mermaid diagram".to_string();
    let elements = catch_unwind(AssertUnwindSafe(|| diagram.to_elements(style, crate::whiteboard::render::measure)))
        .map_err(|_| failed())?;
    // 日期写错时甘特图会宽得离谱，这样的图画出来也没法看
    let sane = |element: &Element| {
        [element.x, element.y, element.width, element.height].iter().all(|length| length.abs() <= MAX_DIAGRAM_LENGTH)
    };
    if elements.iter().all(sane) { Ok(elements) } else { Err(failed()) }
}

/// 文件里读出来的 Mermaid（.mmd 之类）排成画布元素。读不出来是 None。
pub fn import(source: &str, style: Style) -> Option<Vec<Element>> {
    let elements = lay_out(&render(source).ok()?, style).ok()?;
    (!elements.is_empty()).then_some(elements)
}

/// 读一张图。写错的地方返回错误说明；解析器遇到没见过的写法可能直接 panic，这里一并接住。
pub fn render(source: &str) -> Result<Diagram, String> {
    let source = source.to_string();
    let read = catch_unwind(AssertUnwindSafe(move || {
        let empty = |own| Diagram { svg: String::new(), width: 0., height: 0., graph: None, own };
        if let Some(own) = Own::read(&source) {
            return Ok(empty(Some(own)));
        }
        let parsed = mermaid_svg::parse(source.trim()).map_err(|error| error.to_string())?;
        let graph = match &parsed {
            mermaid_svg::Diagram::Flowchart(d) => Some(from_flowchart(d)),
            mermaid_svg::Diagram::State(d) => Some(from_state(d)),
            mermaid_svg::Diagram::Class(d) => Some(from_class(d)),
            _ => None,
        };
        if graph.as_ref().is_some_and(|graph| !graph.nodes.is_empty()) {
            return Ok(Diagram { graph, ..empty(None) });
        }
        // 转不成图形的图：用正文同一个引擎画成矢量图，字体和正文一致
        let mut theme = mermaid_svg::Theme::default_theme();
        theme.font_family = std::borrow::Cow::Borrowed(crate::platform::UI_FONT);
        theme.responsive = false;
        let svg = mermaid_svg::render_diagram_with(&parsed, &theme).map_err(|error| error.to_string())?;
        let (width, height) = (svg_size(&svg, "width").unwrap_or(400.), svg_size(&svg, "height").unwrap_or(300.));
        Ok(Diagram { svg, width, height, graph, own: None })
    }));
    read.unwrap_or_else(|_| Err("this diagram could not be read".into()))
}

/// 整张图作为一个图片元素。
fn picture_element(diagram: &Diagram) -> Element {
    let mut hasher = DefaultHasher::new();
    diagram.svg.hash(&mut hasher);
    let id = format!("mermaid-{:016x}", hasher.finish());
    let mut element = Element::new(Kind::Image, id.clone(), 1, Style::default(), vec2(0., 0.));
    (element.width, element.height) = (diagram.width.max(1.), diagram.height.max(1.));
    element.picture = Some(Picture {
        id,
        mime: SVG_MIME.into(),
        data: Arc::new(diagram.svg.clone().into_bytes()),
    });
    element
}

// ---- 画成元素 ----

/// 一个节点画成的元素，左上角在原点，放好位置后整组平移。第一个是连线连的那个形状；
/// 由几块拼成的（分了栏的框、终点）编成一组，点哪块都是选中整个，一起拖。
fn node_parts(
    node: &Node,
    direction: flow::Direction,
    style: Style,
    measure: Measure,
    next: &mut dyn FnMut(Kind, String) -> Element,
) -> Vec<Element> {
    let id = format!("node-{}", node.id);
    let solid = |element: &mut Element| {
        element.style.background = Some(element.style.stroke);
        element.style.fill = FillStyle::Solid;
    };
    match node.shape {
        Shape::Start => {
            let mut dot = next(Kind::Ellipse, id);
            (dot.width, dot.height) = (START_SIZE, START_SIZE);
            solid(&mut dot);
            return vec![dot];
        }
        Shape::End => {
            let group = vec![format!("{id}-group")];
            let mut ring = next(Kind::Ellipse, id.clone());
            (ring.width, ring.height) = (END_SIZE, END_SIZE);
            ring.groups = group.clone();
            let mut dot = next(Kind::Ellipse, format!("{id}-dot"));
            let inner = END_SIZE - END_DOT_INSET * 2.;
            (dot.x, dot.y, dot.width, dot.height) = (END_DOT_INSET, END_DOT_INSET, inner, inner);
            solid(&mut dot);
            dot.groups = group;
            return vec![ring, dot];
        }
        Shape::ForkJoin => {
            // 分叉、汇合：和排列方向垂直的一根实心横条
            let mut bar = next(Kind::Rectangle, id);
            let across = matches!(direction, flow::Direction::Down | flow::Direction::Up);
            (bar.width, bar.height) = if across { (FORK_LENGTH, FORK_THICKNESS) } else { (FORK_THICKNESS, FORK_LENGTH) };
            solid(&mut bar);
            return vec![bar];
        }
        Shape::Choice => {
            // 选择：Mermaid 里不写字，就是一个小菱形
            let mut choice = next(Kind::Diamond, id);
            (choice.width, choice.height) = (CHOICE_SIZE, CHOICE_SIZE);
            apply_style(&mut choice, &node.style);
            return vec![choice];
        }
        _ => {}
    }
    if let Some((title, sections)) = &node.sections {
        return sectioned(&id, title, sections, &node.style, style, measure, next);
    }
    let kind = match node.shape {
        Shape::Diamond => Kind::Diamond,
        Shape::Circle => Kind::Ellipse,
        _ => Kind::Rectangle,
    };
    let mut element = next(kind, id);
    element.style.round = node.shape == Shape::Round;
    element.text = node.label.clone();
    apply_style(&mut element, &node.style);
    let lines: Vec<&str> = element.text.lines().collect();
    let widest = lines.iter().map(|line| measure(line, style.font_size, style.font).0).fold(0., f32::max);
    let content = widest.min(NODE_TEXT_WIDTH);
    match kind {
        Kind::Diamond | Kind::Ellipse => {
            element.width = (content + NODE_PADDING) / ROUND_TEXT_RATIO;
            element.height = layout::needed_height(&element, measure).max(element.width * ROUND_MIN_ASPECT);
            if node.shape == Shape::Circle {
                let side = element.width.max(element.height);
                (element.width, element.height) = (side, side);
            }
        }
        _ => {
            element.width = content + NODE_PADDING * 2.;
            element.height = layout::needed_height(&element, measure).max(NODE_MIN_HEIGHT);
        }
    }
    vec![element]
}

/// 分了栏的框：最上面一栏是名字（居中），下面每栏一段文字（靠左），栏和栏之间一条横线。
/// 底板是实心的，点框里空白的地方也能选中。
fn sectioned(
    id: &str,
    title: &[String],
    sections: &[Vec<String>],
    source: &NodeStyle,
    style: Style,
    measure: Measure,
    next: &mut dyn FnMut(Kind, String) -> Element,
) -> Vec<Element> {
    let group = vec![format!("{id}-group")];
    let title_size = |line: &str| if is_annotation(line) { NODE_FONT_SIZE * ANNOTATION_RATIO } else { NODE_FONT_SIZE };
    let line_height = |size: f32| measure("Ag", size, style.font).1;
    let width_of = |line: &str, size: f32| measure(line, size, style.font).0;
    // 空的栏（只有方法没有属性的类）不留
    let sections: Vec<&Vec<String>> = sections.iter().filter(|section| !section.is_empty()).collect();
    let widest_title = title.iter().map(|line| width_of(line, title_size(line))).fold(0., f32::max);
    let widest_row = sections.iter().flat_map(|section| section.iter()).map(|line| width_of(line, SECTION_SIZE)).fold(0., f32::max);
    let width = (widest_title.max(widest_row) + SECTION_SIDE * 2.).max(SECTION_MIN_WIDTH);
    let title_height: f32 = title.iter().map(|line| line_height(title_size(line))).sum::<f32>() + SECTION_PADDING * 2.;
    let row = line_height(SECTION_SIZE);
    let height = title_height + sections.iter().map(|section| row * section.len() as f32 + SECTION_PADDING * 2.).sum::<f32>();

    let mut body = next(Kind::Rectangle, id.to_string());
    (body.width, body.height) = (width, height);
    body.style.background = Some(Color::WHITE);
    body.style.fill = FillStyle::Solid;
    apply_style(&mut body, source);
    body.groups = group.clone();
    let (stroke, stroke_width) = (body.style.stroke, body.style.stroke_width);
    let ink = body.text_color.unwrap_or(stroke);
    let mut parts = vec![body];
    let mut y = SECTION_PADDING;
    for (index, line) in title.iter().enumerate() {
        let size = title_size(line);
        let mut text = next(Kind::Text, format!("{id}-title-{index}"));
        text.style.font_size = size;
        text.style.stroke = ink;
        text.text = line.clone();
        (text.width, text.height) = (width_of(line, size), line_height(size));
        (text.x, text.y) = ((width - text.width) / 2., y);
        text.groups = group.clone();
        y += text.height;
        parts.push(text);
    }
    let mut y = title_height;
    for (index, section) in sections.iter().enumerate() {
        let mut divider = next(Kind::Line, format!("{id}-divider-{index}"));
        divider.set_absolute_points(&[vec2(0., y), vec2(width, y)]);
        divider.style.arrow = ArrowKind::Straight;
        divider.style.stroke = stroke;
        divider.style.stroke_width = stroke_width;
        divider.groups = group.clone();
        parts.push(divider);
        let mut text = next(Kind::Text, format!("{id}-section-{index}"));
        text.style.font_size = SECTION_SIZE;
        text.style.stroke = ink;
        text.text = section.join("\n");
        text.width = section.iter().map(|line| width_of(line, SECTION_SIZE)).fold(0., f32::max);
        text.height = row * section.len() as f32;
        (text.x, text.y) = (SECTION_SIDE, y + SECTION_PADDING);
        text.groups = group.clone();
        y += text.height + SECTION_PADDING * 2.;
        parts.push(text);
    }
    parts
}

/// 中间图转成画布元素。位置由 flow.rs 重新排，节点大小按画布的字体量。
/// id 只在这一组里有意义，放进画布时会换成新的。
/// style 是画布当前的样式：没有单独指定样式的图形沿用它的颜色、线宽、手绘程度和字体。
fn elements(graph: &Graph, style: Style, measure: Measure) -> Vec<Element> {
    let style = Style {
        background: None,
        font_size: NODE_FONT_SIZE,
        stroke_style: StrokeStyle::Solid,
        opacity: 100,
        ..style
    };
    let mut seed = 1;
    let mut next = |kind: Kind, id: String| {
        seed += 1;
        Element::new(kind, id, seed, style, vec2(0., 0.))
    };
    let label_size = NODE_FONT_SIZE * EDGE_LABEL_RATIO;

    // 子图：谁套着谁按包含的节点判断；没有节点的画框排不出位置，不要
    let groups: Vec<&Group> = graph.groups.iter().filter(|group| !group.nodes.is_empty()).collect();
    let holds = |outer: usize, inner: usize| {
        outer != inner
            && groups[inner].nodes.iter().all(|node| groups[outer].nodes.contains(node))
            && (groups[outer].nodes.len() > groups[inner].nodes.len() || outer < inner)
    };
    let smallest = |candidates: Vec<usize>| candidates.into_iter().min_by_key(|index| groups[*index].nodes.len());
    let parents: Vec<Option<usize>> =
        (0..groups.len()).map(|inner| smallest((0..groups.len()).filter(|outer| holds(*outer, inner)).collect())).collect();

    let mut ends: HashMap<&str, End> = HashMap::new();
    // 每个节点画成的一组元素，第一个是连线连的形状
    let mut shapes: Vec<Vec<Element>> = Vec::new();
    let mut nodes = Vec::new();
    for (index, node) in graph.nodes.iter().enumerate() {
        let parts = node_parts(node, graph.direction, style, measure, &mut next);
        let group = smallest((0..groups.len()).filter(|group| groups[*group].nodes.contains(&node.id)).collect());
        nodes.push(flow::Node { size: vec2(parts[0].width, parts[0].height), group });
        ends.insert(node.id.as_str(), End::Node(index));
        shapes.push(parts);
    }
    // 连到整个子图、复合状态的线
    for (index, group) in groups.iter().enumerate() {
        ends.entry(group.id.as_str()).or_insert(End::Group(index));
    }
    // 类图的注释：和类一起排（Mermaid 也是这样），用虚线连到它说的那个类，类在命名空间里的也放进去；
    // 单独的注释不连
    let mut note_links: Vec<(usize, End, End)> = Vec::new();
    for (index, (target, text)) in graph.class_notes.iter().enumerate() {
        let mut note = next(Kind::Rectangle, format!("note-{index}"));
        note.text = text.clone();
        note.style.font_size = SECTION_SIZE;
        note.style.background = Some(NOTE_FILL);
        note.style.fill = FillStyle::Solid;
        fit_note(&mut note, measure);
        let at = shapes.len();
        let class = match target.as_deref().and_then(|target| ends.get(target)) {
            Some(End::Node(class)) => Some(*class),
            _ => None,
        };
        nodes.push(flow::Node {
            size: vec2(note.width, note.height),
            group: class.and_then(|class| nodes[class].group),
        });
        shapes.push(vec![note]);
        if let Some(class) = class {
            note_links.push((index, End::Node(at), End::Node(class)));
        }
    }
    let linked: Vec<(usize, End, End)> = graph
        .edges
        .iter()
        .enumerate()
        .filter_map(|(index, edge)| Some((index, *ends.get(edge.from.as_str())?, *ends.get(edge.to.as_str())?)))
        .collect();
    let label_lines = |label: &str| label.lines().count().max(1) as f32;
    let label_wide = |label: &str| label.lines().map(|line| measure(line, label_size, style.font).0).fold(0., f32::max);
    let label_tall = |label: &str| measure("Ag", label_size, style.font).1 * label_lines(label);
    // 画框的名称写在边框外面，也占地方
    let titles = groups
        .iter()
        .map(|group| match group.frame && !group.label.trim().is_empty() {
            true => vec2(measure(&group.label, FRAME_LABEL_SIZE, style.font).0, FRAME_LABEL_HEIGHT),
            false => vec2(0., 0.),
        })
        .collect();
    let placed = flow::layout(&flow::Graph {
        nodes,
        groups: parents,
        titles,
        directions: groups.iter().map(|group| group.direction).collect(),
        edges: linked.iter().chain(&note_links).map(|(_, from, to)| (*from, *to)).collect(),
        peers: linked
            .iter()
            .map(|(index, _, _)| graph.edges[*index].start_head.is_some() && graph.edges[*index].end_head.is_some())
            .chain(note_links.iter().map(|_| false))
            .collect(),
        direction: graph.direction,
        // 类图两头的菱形、三角要一段直线放
        margin: if graph.kind == GraphKind::Class { CLASS_END_ROOM } else { 0. },
        labels: linked
            .iter()
            .map(|(index, _, _)| graph.edges[*index].label.as_deref().map_or(vec2(0., 0.), |label| vec2(label_wide(label), label_tall(label))))
            .collect(),
    });

    let mut elements = Vec::new();
    // 外层的子图先画，里层的盖在上面
    let mut frames: Vec<usize> = (0..groups.len()).collect();
    frames.sort_by_key(|group| std::cmp::Reverse(groups[*group].nodes.len()));
    for group in frames {
        if !groups[group].frame {
            continue;
        }
        let rect = placed.groups[group];
        let mut frame = next(Kind::Frame, format!("frame-{group}"));
        frame.style = Style::default();
        (frame.x, frame.y, frame.width, frame.height) = (rect.x, rect.y, rect.w, rect.h);
        frame.text = groups[group].label.clone();
        let source = &groups[group].style;
        let color = |value: &Option<String>| value.as_deref().and_then(|value| Color::parse(value.trim()));
        frame.style.background = color(&source.fill);
        frame.style.fill = FillStyle::Solid;
        if let Some(stroke) = color(&source.stroke) {
            frame.style.stroke = stroke;
        }
        elements.push(frame);
    }
    let mut bodies = Vec::new();
    for (parts, rect) in shapes.iter_mut().zip(&placed.nodes) {
        for part in parts.iter_mut() {
            (part.x, part.y) = (part.x + rect.x, part.y + rect.y);
        }
        bodies.push(parts[0].clone());
    }
    elements.extend(shapes.into_iter().flatten());

    // 状态图的注释：放在它说的那个状态旁边，挡着别的东西时换到另一边，有线穿过时再往外挪
    // 放好的注释：连线找路、线上的字都要避开
    let mut note_spots: Vec<Rect> = Vec::new();
    let mut taken: Vec<Rect> = placed.nodes.clone();
    for (index, (target, text, left)) in graph.state_notes.iter().enumerate() {
        // 写在复合状态上的放在它的画框旁边
        let area = match ends.get(target.as_str()) {
            Some(End::Node(target)) => placed.nodes[*target],
            Some(End::Group(group)) => placed.groups[*group],
            None => continue,
        };
        let mut element = next(Kind::Rectangle, format!("note-{index}"));
        element.text = text.clone();
        element.style.font_size = SECTION_SIZE;
        element.style.background = Some(NOTE_FILL);
        element.style.fill = FillStyle::Solid;
        fit_note(&mut element, measure);
        let place = |left: bool, push: f32| Rect {
            x: if left { area.x - NOTE_GAP - push - element.width } else { area.right() + NOTE_GAP + push },
            y: area.center().y - element.height / 2.,
            w: element.width,
            h: element.height,
        };
        let fits = |spot: &Rect| {
            !taken.iter().any(|other| other.intersects(spot.expanded(NOTE_GAP / 2.)))
                && !placed.edges.iter().any(|points| points.len() >= 2 && route::blocked(points, &[spot.expanded(LABEL_CLEARANCE)]))
        };
        // 先在写的那一边往外挪几步，挪不开再换到另一边
        let mut tries: Vec<(usize, bool)> = (0..=NOTE_TRIES).flat_map(|step| [(step, *left), (step, !*left)]).collect();
        tries.sort_by_key(|(step, side)| step + if *side == *left { 0 } else { NOTE_SWITCH });
        let spot = tries.into_iter().map(|(step, side)| place(side, step as f32 * NOTE_STEP)).find(fits).unwrap_or_else(|| place(*left, 0.));
        (element.x, element.y) = (spot.x, spot.y);
        taken.push(spot);
        note_spots.push(spot);
        elements.push(element);
    }

    // 排版算出来的线从别的节点上穿过去，或者两头排在同一层没算，就自己绕开节点找一条
    let rect_of = |end: &End| match end {
        End::Node(node) => placed.nodes[*node],
        End::Group(group) => placed.groups[*group],
    };
    let route_for = |from: &End, to: &End, points: &Vec<Vec2>| -> Option<Vec<Vec2>> {
        let (start, end) = (rect_of(from), rect_of(to));
        let obstacles: Vec<Rect> = placed
            .nodes
            .iter()
            .chain(&note_spots)
            .copied()
            .filter(|rect| !rect.contains_rect(start) && !rect.contains_rect(end) && !start.contains_rect(*rect) && !end.contains_rect(*rect))
            .collect();
        if from == to {
            // 自己连自己：排版给的环太小，放不下字和箭头
            Some(route::self_loop(start, LOOP_REACH))
        } else if points.len() >= 2 && !route::blocked(points, &obstacles) {
            Some(points.clone())
        } else if start.contains_rect(end) || end.contains_rect(start) {
            // 子图和自己里面的东西之间没有线可画
            None
        } else {
            let (exit, entry) = facing_sides(start, end);
            let routed = route::elbow(
                route::End { point: exit, shape: Some(start) },
                route::End { point: entry, shape: Some(end) },
                &obstacles,
            );
            (routed.len() >= 2).then_some(routed)
        }
    };
    let bind = |end: &End, point: Vec2| match end {
        End::Node(node) => {
            let target = &bodies[*node];
            target.kind.can_bind().then(|| Bind {
                id: target.id.clone(),
                ratio: target.ratio_of(point),
            })
        }
        End::Group(_) => None,
    };
    // 排版按外接框接线，菱形、圆的边在框的里面：线头顺着走到真正的边上
    let touch = |end: &End, tip: &mut Vec2, before: Vec2| {
        if let End::Node(node) = end {
            *tip = onto_outline(&bodies[*node], *tip, before);
        }
    };
    let mut label_rects: Vec<Rect> = Vec::new();
    for (position, (index, from, to)) in linked.iter().enumerate() {
        let edge = &graph.edges[*index];
        if edge.invisible {
            continue;
        }
        let Some(mut points) = route_for(from, to, &placed.edges[position]) else {
            continue;
        };
        // 字放在排版给它留的位置，另外找路的在线走到一半的地方。压着别的节点、别的线上的字时
        // （比如线从子图里两个节点中间的窄缝穿过去），把节点按字的大小撑大再找一条路，新路上的字不压东西才换
        let mut spot = placed.labels[position].filter(|_| points == placed.edges[position]);
        if let Some(label) = &edge.label {
            let size = vec2(label_wide(label), label_tall(label));
            let (start, end) = (rect_of(from), rect_of(to));
            let others: Vec<Rect> = placed
                .nodes
                .iter()
                .chain(&note_spots)
                .copied()
                .filter(|rect| !rect.contains_rect(start) && !rect.contains_rect(end) && !start.contains_rect(*rect) && !end.contains_rect(*rect))
                .collect();
            let label_at = |points: &[Vec2], spot: Option<Vec2>| {
                let mut probe = Element::new(Kind::Arrow, String::new(), 0, style, vec2(0., 0.));
                probe.style.arrow = ArrowKind::Elbow;
                probe.set_absolute_points(points);
                if let Some(spot) = spot {
                    probe.put_label_near(spot);
                }
                let center = probe.label_center() + vec2(probe.x, probe.y);
                Rect { x: center.x - size.x / 2., y: center.y - size.y / 2., w: size.x, h: size.y }.expanded(LABEL_CLEARANCE)
            };
            let clear = |rect: Rect| !others.iter().chain(&label_rects).any(|other| other.intersects(rect));
            if from != to && !clear(label_at(&points, spot)) {
                let reach = size.x.max(size.y) / 2. + LABEL_CLEARANCE;
                let wide: Vec<Rect> = others.iter().map(|rect| rect.expanded(reach)).collect();
                let (exit, entry) = facing_sides(start, end);
                let other = route::elbow(route::End { point: exit, shape: Some(start) }, route::End { point: entry, shape: Some(end) }, &wide);
                if other.len() >= 2 && !route::blocked(&other, &others) && clear(label_at(&other, None)) {
                    (points, spot) = (other, None);
                }
            }
            label_rects.push(label_at(&points, spot));
        }
        if points.len() < 2 {
            continue;
        }
        let last = points.len() - 1;
        let (second, before) = (points[1], points[last - 1]);
        touch(from, &mut points[0], second);
        touch(to, &mut points[last], before);
        let points = &points;
        let kind = if edge.start_head.is_some() || edge.end_head.is_some() { Kind::Arrow } else { Kind::Line };
        let mut element = next(kind, format!("edge-{index}"));
        element.set_absolute_points(points);
        (element.start_head, element.end_head) = (edge.start_head, edge.end_head);
        // 折线：拐角画成圆角，之后拖动节点时会自己重新找路
        element.style.round = true;
        element.style.arrow = ArrowKind::Elbow;
        // 连线比节点的边框细一点，图密的时候不抢眼
        element.style.stroke_width = element.style.stroke_width.min(EDGE_WIDTH);
        if edge.dashed {
            element.style.stroke_style = StrokeStyle::Dashed;
        }
        if edge.thick {
            element.style.stroke_width = THICK_EDGE_WIDTH;
        }
        let color = |value: &Option<String>| value.as_deref().and_then(|value| Color::parse(value.trim()));
        if let Some(stroke) = color(&edge.stroke) {
            element.style.stroke = stroke;
        }
        if let Some(width) = edge.stroke_width {
            element.style.stroke_width = width.clamp(0.5, 8.);
        }
        element.start_bind = bind(from, points[0]);
        element.end_bind = bind(to, points[points.len() - 1]);
        // 连线上的字写在线上（和 Excalidraw 一样），拖节点、线换路时跟着走，双击能改
        if let Some(label) = &edge.label {
            element.text = label.clone();
            element.style.font_size = label_size;
            if let Some(spot) = spot {
                element.put_label_near(spot);
            }
            element.text_color = color(&edge.label_color);
        }
        let ink = element.style.stroke;
        elements.push(element);
        // 数量和它那头的类编成一组：拖类时跟着线头走，不会留在原地
        let mut group_with = |end: &End| -> Vec<String> {
            let End::Node(node) = end else {
                return Vec::new();
            };
            let id = &bodies[*node].id;
            let Some(body) = elements.iter_mut().find(|element| element.id == *id) else {
                return Vec::new();
            };
            if body.groups.is_empty() {
                body.groups = vec![format!("{id}-group")];
            }
            body.groups.clone()
        };
        let owners = [group_with(from), group_with(to)];

        // 类图关系两头的数量：写在端点旁边，离开标记，线的一侧
        for (content, at_start) in [(&edge.start_label, true), (&edge.end_label, false)] {
            let Some(content) = content.clone() else {
                continue;
            };
            let last = points.len() - 1;
            let (tip, inner) = if at_start { (points[0], points[1]) } else { (points[last], points[last - 1]) };
            let toward = inner - tip;
            let along = toward * (1. / toward.length().max(0.001));
            let across = vec2(-along.y, along.x);
            let mut text = next(Kind::Text, format!("edge-{index}-{}", if at_start { "start" } else { "end" }));
            text.style.font_size = SECTION_SIZE;
            text.style.stroke = ink;
            text.width = content.lines().map(|line| measure(line, SECTION_SIZE, style.font).0).fold(0., f32::max);
            text.height = measure("Ag", SECTION_SIZE, style.font).1 * content.lines().count().max(1) as f32;
            text.text = content;
            let reach = CARDINALITY_ALONG + (along.x.abs() * text.width + along.y.abs() * text.height) / 2.;
            let aside = CARDINALITY_GAP + (across.x.abs() * text.width + across.y.abs() * text.height) / 2.;
            let center = tip + along * reach + across * aside;
            (text.x, text.y) = (center.x - text.width / 2., center.y - text.height / 2.);
            text.groups = owners[usize::from(!at_start)].clone();
            elements.push(text);
        }
    }
    // 注释和类之间的虚线：两头都连着，拖哪个都跟着走
    for ((note, from, to), points) in note_links.iter().zip(placed.edges.get(linked.len()..).unwrap_or_default()) {
        let Some(points) = route_for(from, to, points) else {
            continue;
        };
        let mut link = next(Kind::Arrow, format!("note-{note}-link"));
        link.set_absolute_points(&points);
        (link.start_head, link.end_head) = (None, None);
        link.style.round = true;
        link.style.arrow = ArrowKind::Elbow;
        link.style.stroke_width = link.style.stroke_width.min(EDGE_WIDTH);
        link.style.stroke_style = StrokeStyle::Dashed;
        link.start_bind = bind(from, points[0]);
        link.end_bind = bind(to, points[points.len() - 1]);
        elements.push(link);
    }
    elements
}

#[cfg(test)]
mod tests;
