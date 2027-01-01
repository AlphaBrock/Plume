//! 把排好版的中间图画成白板元素。

use std::collections::HashMap;

use crate::whiteboard::core::layout::{self, Measure};
use crate::whiteboard::core::model::{
    ArrowKind, Bind, Color, Element, FRAME_LABEL_HEIGHT, FRAME_LABEL_SIZE, FillStyle, Font, Form, Kind, Rect,
    StrokeStyle, Style, Vec2, vec2,
};
use crate::whiteboard::core::{route, tex};
use crate::whiteboard::render::formula;

use crate::whiteboard::mermaid::flow::End;

use super::{Graph, GraphKind, Group, Node, Shape, flow};
use super::style::{NodeStyle, apply_style};
use super::text::is_annotation;

const EDGE_WIDTH: f32 = 1.5;
const THICK_EDGE_WIDTH: f32 = 4.;
pub(super) const NODE_FONT_SIZE: f32 = 16.;
/// 节点里的文字超过这个宽度就换行
const NODE_TEXT_WIDTH: f32 = 220.;
const NODE_PADDING: f32 = 22.;
const NODE_MIN_HEIGHT: f32 = 44.;
/// 菱形和椭圆里能写字的宽度占外接框的比例，以及它们最扁能到多少
const ROUND_TEXT_RATIO: f32 = 0.6;
const ROUND_MIN_ASPECT: f32 = 0.55;
/// 连线上的字比节点里的小一点
pub(super) const EDGE_LABEL_RATIO: f32 = 0.85;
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
pub(super) const NOTE_FILL: Color = Color(0xff, 0xf3, 0xbf);
/// 类图的关系线拐进类之前至少走这么长的直线，放得下菱形、三角；自己连自己的线往外伸多远
const CLASS_END_ROOM: f32 = 40.;
const LOOP_REACH: f32 = 40.;
/// 类图关系两头的数量（1、0..*）：离端点留出标记的长度，离线隔一点
const CARDINALITY_ALONG: f32 = 20.;
const CARDINALITY_GAP: f32 = 6.;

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
    if !(matches!(shape.kind, Kind::Diamond | Kind::Ellipse) || shape.form().is_some()) || length <= 0. {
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
    if let Shape::Special(form) = node.shape {
        element.set_form(Some(form));
    }
    apply_style(&mut element, &node.style);
    label_shape(element, node.shape == Shape::Circle, &node.label, style, measure)
}

/// 给定好样子的形状写上字，并按字定大小。`style` 是字号和字体，`circle` 是宽高要一样。
pub(crate) fn label_shape(mut element: Element, circle: bool, label: &str, style: Style, measure: Measure) -> Vec<Element> {
    // 写了公式的节点：空的形状中间放一条排好的公式，编成一组。公式写错了就还是显示源码
    if let Some(tex) = tex::whole(label) {
        let (id, seed) = (format!("{}-formula", element.id), element.seed);
        let ink = Style { stroke: element.text_color.unwrap_or(element.style.stroke), ..style };
        if let Ok(mut inner) = formula::element(id, seed, &tex, ink) {
            let room = formula::room(element.kind, vec2(inner.width, inner.height));
            (element.width, element.height) = (room.x, room.y.max(NODE_MIN_HEIGHT));
            if element.form() == Some(Form::Cylinder) {
                element.height += element.form_inset() * 2.;
            }
            if circle {
                let side = element.width.max(element.height);
                (element.width, element.height) = (side, side);
            }
            let lid = if element.form() == Some(Form::Cylinder) { element.form_inset() } else { 0. };
            (inner.x, inner.y) = ((element.width - inner.width) / 2., (element.height - inner.height) / 2. + lid);
            element.text_color = None;
            element.groups = vec![format!("{}-group", element.id)];
            inner.groups = element.groups.clone();
            return vec![element, inner];
        }
    }
    element.text = tex::readable(label);
    let lines: Vec<&str> = element.text.lines().collect();
    let widest = lines.iter().map(|line| measure(line, style.font_size, style.font).0).fold(0., f32::max);
    let content = widest.min(NODE_TEXT_WIDTH);
    match element.kind {
        Kind::Diamond | Kind::Ellipse => {
            element.width = (content + NODE_PADDING) / ROUND_TEXT_RATIO;
            element.height = layout::needed_height(&element, measure).max(element.width * ROUND_MIN_ASPECT);
            if circle {
                let side = element.width.max(element.height);
                (element.width, element.height) = (side, side);
            }
        }
        _ => {
            element.width = content + NODE_PADDING * 2.;
            element.height = layout::needed_height(&element, measure).max(NODE_MIN_HEIGHT);
            if matches!(element.form(), Some(Form::Hexagon | Form::Slanted)) {
                element.width += element.form_inset() * 2.;
            }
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
pub(super) fn elements(graph: &Graph, style: Style, measure: Measure) -> Vec<Element> {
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
            true => vec2(measure(&group.label, FRAME_LABEL_SIZE, Font::Normal).0, FRAME_LABEL_HEIGHT),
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
