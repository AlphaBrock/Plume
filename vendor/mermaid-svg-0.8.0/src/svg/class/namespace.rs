//! Namespace frames for class diagrams. A namespace is a layout cluster (as a
//! flowchart subgraph is): the compound layout keeps its classes together
//! and every other class out of its frame, so no class straddles a border
//! and two namespaces never overlap. The frames come back from the layout.

use std::collections::HashMap;

use crate::parse::ClassDiagram;
use crate::sugiyama::{Cluster, NodeId};

/// Room between a frame and the classes it holds.
pub(super) const FRAME_PAD: f64 = 12.0;
/// Height of the title band at the top of a frame.
pub(super) const HEADER_H: f64 = 18.0;

/// A namespace's drawn frame in screen space, tied back to `d.namespaces[idx]`.
pub(super) struct NsFrame {
    pub idx: usize,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Each namespace's parent: the nearest earlier namespace one level up
/// (namespaces are listed in source order, a nested one after its parent).
fn parents(d: &ClassDiagram) -> Vec<Option<usize>> {
    let mut stack: Vec<usize> = Vec::new();
    d.namespaces
        .iter()
        .enumerate()
        .map(|(i, ns)| {
            stack.truncate(ns.depth);
            let parent = stack.last().copied();
            stack.push(i);
            parent
        })
        .collect()
}

/// The namespaces as layout clusters. A class listed under a nested
/// namespace counts toward its ancestors too (`class_names`), so each
/// cluster keeps only the classes no child of it lists; a class in two
/// unrelated namespaces belongs to the last one. `pad` is the frame's
/// padding in layout space, title band included; `min` its least size.
pub(super) fn clusters(
    d: &ClassDiagram,
    id_to_u32: &HashMap<String, NodeId>,
    pad: [f64; 4],
    min: impl Fn(usize) -> (f64, f64),
) -> Vec<Cluster> {
    let parent = parents(d);
    // The deepest namespace listing each class owns it.
    let mut owner: HashMap<NodeId, usize> = HashMap::new();
    for (i, ns) in d.namespaces.iter().enumerate() {
        for name in &ns.class_names {
            let Some(&u) = id_to_u32.get(name) else {
                continue;
            };
            match owner.get(&u) {
                Some(&o) if d.namespaces[o].depth > ns.depth => {}
                _ => {
                    owner.insert(u, i);
                }
            }
        }
    }
    let mut nodes: Vec<Vec<NodeId>> = vec![Vec::new(); d.namespaces.len()];
    let mut owned: Vec<(NodeId, usize)> = owner.into_iter().collect();
    owned.sort_unstable();
    for (u, i) in owned {
        nodes[i].push(u);
    }
    nodes
        .into_iter()
        .enumerate()
        .map(|(i, nodes)| Cluster {
            parent: parent[i],
            nodes,
            pad,
            min: min(i),
            ..Cluster::default()
        })
        .collect()
}

/// Where a frame's title is centred along its top: the middle when no edge
/// crosses it there, else the nearest place along the top that no edge
/// crosses (an edge entering the frame from above would run through a
/// centred title). `edges` are the drawn edges as polylines; `title_w` the
/// title's width.
pub(super) fn title_x(f: &NsFrame, title_w: f64, edges: &[Vec<(f64, f64)>]) -> f64 {
    let half = title_w / 2.0 + 4.0;
    let (y0, y1) = (f.y + 2.0, f.y + HEADER_H + 2.0);
    let clear = |cx: f64| {
        let (x0, x1) = (cx - half, cx + half);
        let inside = |(x, y): (f64, f64)| x > x0 && x < x1 && y > y0 && y < y1;
        !edges.iter().any(|pts| {
            pts.windows(2).any(|w| {
                let (a, b) = (w[0], w[1]);
                let steps = ((b.0 - a.0).hypot(b.1 - a.1) / 2.0).ceil().max(1.0) as usize;
                (0..=steps).any(|k| {
                    let t = k as f64 / steps as f64;
                    inside((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t))
                })
            })
        })
    };
    let mid = f.x + f.w / 2.0;
    let (lo, hi) = (f.x + FRAME_PAD + half, f.x + f.w - FRAME_PAD - half);
    if clear(mid) || lo > hi {
        return mid;
    }
    let mut step = 4.0;
    while mid - step >= lo || mid + step <= hi {
        for cx in [mid - step, mid + step] {
            if (lo..=hi).contains(&cx) && clear(cx) {
                return cx;
            }
        }
        step += 4.0;
    }
    mid
}
