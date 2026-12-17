//! Class diagram renderer. Boxes with three compartments (name, attributes,
//! methods), connected by relationship lines whose markers depend on kind.

use std::collections::HashMap;

use crate::parse::{ClassDiagram, ClassNote, FlowDirection};
use crate::sugiyama::{layout_with, Graph, LayoutConfig, NodeId, RouteKey};

use super::builder::{curve_basis_points, split_label_lines, SvgBuilder};
use super::geometry::{clip_rect, fit_edges};
use super::graph_edges::{centre_loops, label_size, EdgeSet};
use super::metrics::font_scale;
use super::theme::Theme;

mod boxes;
mod detour;
mod members;
mod namespace;
mod relations;
#[cfg(test)]
mod tests;

use boxes::{class_size, draw_class};
use namespace::NsFrame;
use relations::{define_markers, draw_relation};

const CHAR_W: f64 = 7.5;
const LINE_H: f64 = 18.0;
const PAD_X: f64 = 14.0;
const HEADER_PAD: f64 = 24.0;
const COMPARTMENT_PAD: f64 = 8.0;
/// Height reserved for an empty attribute/method compartment. Upstream always
/// draws the three-compartment box (name + attributes + methods), so a
/// memberless class shows two empty rows rather than a single plain rect.
const EMPTY_COMPARTMENT_H: f64 = 20.0;
const MIN_W: f64 = 110.0;
/// Least distance between two relation ends on one class face: a marker
/// spans about 21px across its edge.
const END_GAP: f64 = 32.0;
/// How far a relation runs straight out of its class before it turns, so
/// its marker (about 24px long) sits square on the face.
const END_LEAD: f64 = 34.0;
const CANVAS_PAD: f64 = 24.0;

pub(crate) fn render(d: &ClassDiagram, theme: &Theme) -> String {
    let fg = &theme.fg;
    if d.classes.is_empty() {
        let mut svg = SvgBuilder::new(40.0, 40.0).theme(theme);
        define_markers(&mut svg, theme);
        return svg.finish();
    }

    let dir = d.direction;
    let sizes: Vec<(f64, f64)> = d
        .classes
        .iter()
        .map(|c| class_size(c, theme.font_size))
        .collect();
    let id_to_u32: HashMap<String, NodeId> = d
        .classes
        .iter()
        .enumerate()
        .map(|(i, c)| (c.name.clone(), i as NodeId))
        .collect();
    let nodes: Vec<NodeId> = (0..d.classes.len() as NodeId).collect();
    let horizontal = matches!(dir, FlowDirection::LeftRight | FlowDirection::RightLeft);
    let set = EdgeSet::new(
        &d.relations,
        |r| Some((*id_to_u32.get(&r.from)?, *id_to_u32.get(&r.to)?)),
        |r| Some(label_size(r.label.as_ref()?, theme.font_size)),
        horizontal,
    );
    let node_size_su: HashMap<NodeId, (f64, f64)> = d
        .classes
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let (w, h) = sizes[i];
            let s = match dir {
                FlowDirection::LeftRight | FlowDirection::RightLeft => (h, w),
                _ => (w, h),
            };
            (i as NodeId, s)
        })
        .collect();

    // Namespaces are layout clusters: their title band sits on the side
    // that ends up on top on screen.
    let (p, t) = (namespace::FRAME_PAD, namespace::FRAME_PAD + namespace::HEADER_H);
    let pad = match dir {
        FlowDirection::TopDown => [t, p, p, p],
        FlowDirection::BottomTop => [p, t, p, p],
        FlowDirection::LeftRight | FlowDirection::RightLeft => [p, p, t, p],
    };
    let clusters = namespace::clusters(d, &id_to_u32, pad, |i| {
        let ns = &d.namespaces[i];
        let title = ns.label.as_deref().unwrap_or(&ns.name);
        let w = super::metrics::text_width(title, 7.0, 12.0) + 2.0 * namespace::FRAME_PAD;
        if horizontal {
            (0.0, w)
        } else {
            (w, 0.0)
        }
    });
    let g = Graph {
        nodes,
        edges: set.edges.clone(),
        node_size: node_size_su,
        edge_label: set.labels.clone(),
        clusters,
        ..Graph::default()
    };
    let cfg = LayoutConfig {
        straight_chains: true,
        ..LayoutConfig::default()
    };
    let layout = layout_with(&g, &cfg).unwrap_or_default();
    let (raw_w, raw_h) = (layout.width, layout.height);
    let (canvas_w, canvas_h) = match dir {
        FlowDirection::TopDown | FlowDirection::BottomTop => (raw_w, raw_h),
        FlowDirection::LeftRight | FlowDirection::RightLeft => (raw_h, raw_w),
    };

    let transform = move |(sx, sy): (f64, f64)| -> (f64, f64) {
        let (tx, ty) = match dir {
            FlowDirection::TopDown => (sx, sy),
            FlowDirection::BottomTop => (sx, raw_h - sy),
            FlowDirection::LeftRight => (sy, sx),
            FlowDirection::RightLeft => (raw_h - sy, sx),
        };
        (tx + CANVAS_PAD, ty + CANVAS_PAD)
    };

    let mut pos: HashMap<NodeId, (f64, f64)> = (0..d.classes.len() as NodeId)
        .map(|u| (u, transform(layout.node_pos[&u])))
        .collect();
    let mut edge_pts = set.routes(&layout, transform);
    centre_loops(&mut edge_pts, |u| pos.get(&u).copied());
    let keys: Vec<Option<RouteKey>> = (0..d.relations.len())
        .map(|k| set.key(&layout, k))
        .collect();

    let mut frames: Vec<NsFrame> = layout
        .cluster_box
        .iter()
        .enumerate()
        .filter_map(|(idx, b)| {
            let b = (*b)?;
            let (p, q) = (transform((b[0], b[1])), transform((b[2], b[3])));
            let (x, y) = (p.0.min(q.0), p.1.min(q.1));
            Some(NsFrame {
                idx,
                x,
                y,
                w: (p.0 - q.0).abs(),
                h: (p.1 - q.1).abs(),
            })
        })
        .collect();

    // A namespace frame's header band extends above/left of its
    // topmost/leftmost member; translate everything so nothing is clipped.
    let min_left = pos
        .iter()
        .map(|(u, &(x, _))| x - sizes[*u as usize].0 / 2.0)
        .chain(frames.iter().map(|f| f.x))
        .fold(f64::INFINITY, f64::min);
    let min_top = frames.iter().map(|f| f.y).fold(f64::INFINITY, f64::min);
    let shift_x = (-min_left).max(0.0);
    let shift_y = (-min_top).max(0.0);
    if shift_x > 0.0 || shift_y > 0.0 {
        for p in pos.values_mut() {
            p.0 += shift_x;
            p.1 += shift_y;
        }
        for v in edge_pts.values_mut() {
            for p in v.iter_mut() {
                p.0 += shift_x;
                p.1 += shift_y;
            }
        }
        for f in &mut frames {
            f.x += shift_x;
            f.y += shift_y;
        }
    }

    let mut width = canvas_w + CANVAS_PAD * 2.0;
    let mut height = canvas_h + CANVAS_PAD * 2.0 + shift_y;
    for (u, &(x, _)) in &pos {
        width = width.max(x + sizes[*u as usize].0 / 2.0 + CANVAS_PAD);
    }
    for f in &frames {
        width = width.max(f.x + f.w + CANVAS_PAD);
        height = height.max(f.y + f.h + CANVAS_PAD);
    }
    // Where each relation's label sits, taken before a detour adds
    // waypoints (the layout finds a label by its waypoint's index).
    let mut label_at: Vec<Option<(f64, f64)>> = (0..d.relations.len())
        .map(|k| {
            let route = keys[k].as_ref().and_then(|key| edge_pts.get(key))?;
            set.label_at(&layout, k, route)
        })
        .collect();
    // Ends spread along their classes' faces and leave them square, then
    // relations running through a class go round it.
    let boxes: HashMap<NodeId, [f64; 4]> = pos
        .iter()
        .map(|(&u, &(x, y))| {
            let (w, h) = sizes[u as usize];
            (u, [x - w / 2.0, y - h / 2.0, x + w / 2.0, y + h / 2.0])
        })
        .collect();
    let mut lines = super::ports::spread_ends(&edge_pts, &boxes, matches!(dir, FlowDirection::TopDown | FlowDirection::BottomTop),
        END_GAP,
        END_LEAD,
    );
    let label_boxes: HashMap<RouteKey, [f64; 4]> = set
        .label_sizes()
        .filter_map(|(k, (w, h))| {
            let (x, y) = label_at.get(k).copied().flatten()?;
            Some((keys[k]?, [x - w / 2.0, y - h / 2.0, x + w / 2.0, y + h / 2.0]))
        })
        .collect();
    detour::detour_all(&mut lines, &boxes, &label_boxes);
    let drawn = lines.values().map(|p| curve_basis_points(&p.line));
    let placed: Vec<(f64, f64)> = set
        .label_sizes()
        .filter_map(|(k, (w, h))| {
            let (x, y) = label_at.get(k).copied().flatten()?;
            Some([(x - w / 2.0, y - h / 2.0), (x + w / 2.0, y + h / 2.0)])
        })
        .flatten()
        .collect();
    let ((dx, dy), size) = fit_edges(drawn.flatten().chain(placed), (width, height), CANVAS_PAD);
    (width, height) = size;
    for p in pos
        .values_mut()
        .chain(edge_pts.values_mut().flatten())
        .chain(lines.values_mut().flat_map(|l| l.line.iter_mut()))
    {
        p.0 += dx;
        p.1 += dy;
    }
    for f in &mut frames {
        f.x += dx;
        f.y += dy;
    }
    for p in label_at.iter_mut().flatten() {
        p.0 += dx;
        p.1 += dy;
    }

    // Notes are laid out in a row below the diagram body; grow the canvas to fit.
    let mut notes: Vec<NoteBox> = Vec::new();
    if !d.notes.is_empty() {
        let mut nx = CANVAS_PAD;
        let ny = height + NOTE_GAP;
        let mut row_h: f64 = 0.0;
        for note in &d.notes {
            let (nw, nh) = note_size(&note.text, theme.font_size);
            notes.push(NoteBox {
                note,
                x: nx,
                y: ny,
                w: nw,
                h: nh,
            });
            nx += nw + NOTE_GAP;
            row_h = row_h.max(nh);
        }
        width = width.max(nx - NOTE_GAP + CANVAS_PAD);
        height = ny + row_h + CANVAS_PAD;
    }

    let mut svg = SvgBuilder::new(width, height).theme(theme);
    define_markers(&mut svg, theme);

    // Namespace frames first — a solid light-yellow rect with the title centered
    // at the top, matching upstream (moved along the top where an edge would
    // cross it). Drawn before the relations and class boxes so its fill sits
    // behind them rather than covering them.
    let drawn_edges: Vec<Vec<(f64, f64)>> = lines
        .values()
        .map(|p| curve_basis_points(&p.line))
        .collect();
    for f in &frames {
        let ns = &d.namespaces[f.idx];
        svg.rect(
            f.x,
            f.y,
            f.w,
            f.h,
            &format!(
                "fill=\"{}\" stroke=\"{}\" stroke-width=\"1\" rx=\"4\"",
                theme.flow_cluster_fill, theme.flow_cluster_stroke
            ),
        );
        let title = ns.label.as_deref().unwrap_or(&ns.name);
        let title_w = super::metrics::text_width(title, 7.0, 12.0);
        svg.text(
            namespace::title_x(f, title_w, &drawn_edges),
            f.y + 16.0,
            &format!("text-anchor=\"middle\" fill=\"{fg}\" font-size=\"12\""),
            title,
        );
    }

    // Relations first: draw every path, collecting each labeled relation's
    // clipped polyline, then resolve all label positions in one pass so two
    // unrelated relations whose labels would collide land apart.
    let mut label_slots: Vec<super::label_layout::LabelSlot> = Vec::new();
    let mut labels: Vec<&str> = Vec::new();
    for (k, rel) in d.relations.iter().enumerate() {
        let Some(pts) = keys[k].as_ref().and_then(|key| lines.get(key)).map(|p| &p.line) else {
            continue;
        };
        if pts.len() < 2 {
            continue;
        }
        let clipped = draw_relation(&mut svg, pts, rel, theme);
        if let Some(label) = &rel.label {
            label_slots.push(super::label_layout::LabelSlot {
                polyline: clipped,
                size: label_size(label, theme.font_size),
                at: label_at[k],
            });
            labels.push(label);
        }
    }
    let label_positions = super::label_layout::layout_edge_labels(&label_slots);
    for (pos, text) in label_positions.into_iter().zip(labels) {
        super::label::draw_edge_label(&mut svg, pos, text, theme);
    }

    // Classes.
    for (i, c) in d.classes.iter().enumerate() {
        let center = pos[&(i as NodeId)];
        draw_class(&mut svg, center, sizes[i], c, &d.class_defs, theme);
    }

    // Notes (yellow sticky boxes) with a dashed connector to their target class.
    for nb in &notes {
        if let Some(target) = &nb.note.target {
            if let Some(&u) = id_to_u32.get(target) {
                let center = pos[&u];
                let anchor = (nb.x + nb.w / 2.0, nb.y);
                let end = clip_rect(anchor, center, sizes[u as usize]);
                svg.line(
                    anchor.0,
                    anchor.1,
                    end.0,
                    end.1,
                    &format!("stroke=\"{fg}\" stroke-width=\"1\" stroke-dasharray=\"4 3\""),
                );
            }
        }
        draw_note(&mut svg, nb, theme);
    }

    svg.finish()
}

const NOTE_GAP: f64 = 18.0;
const NOTE_PAD: f64 = 8.0;

struct NoteBox<'a> {
    note: &'a ClassNote,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn note_size(text: &str, font_size: f64) -> (f64, f64) {
    let lines = split_label_lines(text);
    let max_chars = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let w = (max_chars as f64 * CHAR_W * font_scale(font_size) + NOTE_PAD * 2.0).max(60.0);
    let h = lines.len().max(1) as f64 * LINE_H + NOTE_PAD * 2.0;
    (w, h)
}

fn draw_note(svg: &mut SvgBuilder, nb: &NoteBox, theme: &Theme) {
    let fg = &theme.fg;
    svg.rect(
        nb.x,
        nb.y,
        nb.w,
        nb.h,
        "fill=\"#fff5ad\" stroke=\"#aaaa33\" stroke-width=\"1\" rx=\"2\"",
    );
    let lines = split_label_lines(&nb.note.text);
    let mut y = nb.y + NOTE_PAD + LINE_H - 5.0;
    for line in lines {
        svg.text(
            nb.x + NOTE_PAD,
            y,
            &format!("fill=\"{fg}\" font-size=\"13\""),
            line,
        );
        y += LINE_H;
    }
}
