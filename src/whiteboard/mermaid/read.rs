//! 从 mermaid-svg 的语法树读出中间图。

use std::collections::HashMap;

use mermaid_svg::ast::{
    ClassDiagram, ClassRelationKind, EdgeHead, EdgeLine, FlowDirection, FlowchartDiagram, MemberKind,
    NodeShape, NotePosition, StateDiagram, StateKind, Visibility,
};

use crate::whiteboard::core::model::{Form, Head};
use crate::whiteboard::core::tex::readable;

use super::{Edge, Graph, GraphKind, Group, Node, Shape, flow};
use super::style::{NodeStyle, resolve_style};
use super::text::{generics, plain, with_math};

fn direction(direction: FlowDirection) -> flow::Direction {
    match direction {
        FlowDirection::BottomTop => flow::Direction::Up,
        FlowDirection::LeftRight => flow::Direction::Right,
        FlowDirection::RightLeft => flow::Direction::Left,
        _ => flow::Direction::Down,
    }
}

// ---- 从 mermaid-svg 的语法树读出中间图 ----

pub(super) fn from_flowchart(d: &FlowchartDiagram) -> Graph {
    let nodes = d
        .nodes
        .iter()
        .map(|node| Node {
            id: node.id.clone(),
            shape: match node.shape {
                NodeShape::Round | NodeShape::Stadium => Shape::Round,
                NodeShape::Rhombus => Shape::Diamond,
                NodeShape::Circle | NodeShape::DoubleCircle | NodeShape::FilledCircle | NodeShape::CrossedCircle => Shape::Circle,
                NodeShape::Cylinder => Shape::Special(Form::Cylinder),
                NodeShape::Hexagon => Shape::Special(Form::Hexagon),
                NodeShape::Parallelogram => Shape::Special(Form::Slanted),
                NodeShape::Subroutine => Shape::Special(Form::Walled),
                _ => Shape::Rect,
            },
            label: with_math(&node.text),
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

pub(super) fn from_state(d: &StateDiagram) -> Graph {
    let composite: HashMap<&str, usize> = d.composites.iter().enumerate().map(|(i, c)| (c.id.as_str(), i)).collect();
    let label_of = |id: &str| {
        d.states
            .iter()
            .find(|state| state.id == id)
            .map(|state| with_math(if state.label.is_empty() { &state.id } else { &state.label }))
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
        groups.push(Group { id: comp.id.clone(), label: readable(&label_of(&comp.id)), nodes, direction: None, style, frame: true });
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

pub(super) fn from_class(d: &ClassDiagram) -> Graph {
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
