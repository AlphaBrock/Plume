//! Relations kept off the classes they do not join. The layout routes an
//! edge through the gaps between layers, but the run into an end (from a
//! label, or where the drawn curve bends) can still cut across a class
//! beside that end. Such an edge goes round the class it crosses: through one
//! extra waypoint off a corner or the middle of a side, or two along a whole
//! side. Of the ways that clear every class, the one taken is the shortest,
//! weighed against crossing other relations, grazing a class and running
//! over another relation's label. The waypoints go between an edge's square
//! runs out of its end faces (`ports`), so its markers stay upright.

use std::collections::HashMap;

use crate::svg::builder::curve_basis_points;
use crate::svg::ports::Ported;
use crate::sugiyama::{NodeId, RouteKey};

type Pt = (f64, f64);
type Box4 = [f64; 4];

/// How far a detour waypoint sits from the class it goes round.
const CLEAR: f64 = 20.0;
/// A sample this far inside a class counts as running through it.
const INSET: f64 = 2.0;
/// A sample this close outside a class grazes it.
const GRAZE: f64 = 6.0;
/// Penalties, in pixels of extra length.
const CROSS_COST: f64 = 60.0;
const GRAZE_COST: f64 = 120.0;
const LABEL_COST: f64 = 200.0;

fn within(p: Pt, b: &Box4, pad: f64) -> bool {
    p.0 > b[0] - pad && p.0 < b[2] + pad && p.1 > b[1] - pad && p.1 < b[3] + pad
}

fn length(pts: &[Pt]) -> f64 {
    pts.windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum()
}

/// Whether segments `a`-`b` and `c`-`d` properly cross.
fn cross(a: Pt, b: Pt, c: Pt, d: Pt) -> bool {
    let o = |p: Pt, q: Pt, r: Pt| (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0);
    let (d1, d2, d3, d4) = (o(c, d, a), o(c, d, b), o(a, b, c), o(a, b, d));
    d1 * d2 < 0.0 && d3 * d4 < 0.0
}

fn crossings(a: &[Pt], b: &[Pt]) -> usize {
    a.windows(2)
        .map(|s| {
            b.windows(2)
                .filter(|t| cross(s[0], s[1], t[0], t[1]))
                .count()
        })
        .sum()
}

struct Scene<'a> {
    boxes: &'a [(NodeId, Box4)],
    labels: &'a [Box4],
}

impl Scene<'_> {
    /// The first class `drawn` runs through, other than its own `ends`.
    fn hit(&self, drawn: &[Pt], ends: [NodeId; 2]) -> Option<Box4> {
        self.boxes
            .iter()
            .find(|(u, b)| !ends.contains(u) && drawn.iter().any(|&p| within(p, b, -INSET)))
            .map(|&(_, b)| b)
    }

    /// Length plus penalties for `drawn` among the other relations `others`.
    fn cost(&self, drawn: &[Pt], ends: [NodeId; 2], own_label: Option<Box4>, others: &[&[Pt]]) -> f64 {
        let grazes = self
            .boxes
            .iter()
            .filter(|(u, b)| !ends.contains(u) && drawn.iter().any(|&p| within(p, b, GRAZE)))
            .count();
        let labels = self
            .labels
            .iter()
            .filter(|l| Some(**l) != own_label && drawn.iter().any(|&p| within(p, l, 2.0)))
            .count();
        let crossed: usize = others.iter().map(|o| crossings(drawn, o)).sum();
        length(drawn)
            + CROSS_COST * crossed as f64
            + GRAZE_COST * grazes as f64
            + LABEL_COST * labels as f64
    }
}

/// The ways round box `b`: one waypoint off a corner or a side's middle, or
/// two along a side (in either order).
fn ways_round(b: Box4) -> Vec<Vec<Pt>> {
    let (x0, y0, x1, y1) = (b[0] - CLEAR, b[1] - CLEAR, b[2] + CLEAR, b[3] + CLEAR);
    let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
    let mut out: Vec<Vec<Pt>> = [
        (x0, y0),
        (x1, y0),
        (x0, y1),
        (x1, y1),
        (x0, cy),
        (x1, cy),
        (cx, y0),
        (cx, y1),
    ]
    .iter()
    .map(|&p| vec![p])
    .collect();
    for (a, c) in [
        ((x0, y0), (x1, y0)),
        ((x0, y1), (x1, y1)),
        ((x0, y0), (x0, y1)),
        ((x1, y0), (x1, y1)),
    ] {
        out.push(vec![a, c]);
        out.push(vec![c, a]);
    }
    out
}

/// Steer every relation in `lines` round the classes it runs through.
/// `boxes` are the classes; `labels` the relation labels' boxes, by route.
pub(super) fn detour_all(
    lines: &mut HashMap<RouteKey, Ported>,
    boxes: &HashMap<NodeId, Box4>,
    labels: &HashMap<RouteKey, Box4>,
) {
    let mut sorted: Vec<(NodeId, Box4)> = boxes.iter().map(|(&u, &b)| (u, b)).collect();
    sorted.sort_by_key(|&(u, _)| u);
    let label_boxes: Vec<Box4> = labels.values().copied().collect();
    let scene = Scene {
        boxes: &sorted,
        labels: &label_boxes,
    };
    let mut keys: Vec<RouteKey> = lines.keys().copied().collect();
    keys.sort_unstable();
    let mut drawn: HashMap<RouteKey, Vec<Pt>> = keys
        .iter()
        .map(|k| (*k, curve_basis_points(&lines[k].line)))
        .collect();
    for key in keys {
        let (u, v, _) = key;
        if u == v {
            continue;
        }
        let ends = [u, v];
        let Some(ported) = lines.get(&key) else {
            continue;
        };
        let (mut line, run) = (ported.line.clone(), ported.ends);
        // A few rounds: going round one class may meet another.
        for _ in 0..3 {
            let Some(b) = scene.hit(&drawn[&key], ends) else {
                break;
            };
            // Waypoints go after the start's square run, before the end's.
            let (first, last) = (run[0].max(1) - 1, line.len().saturating_sub(run[1]));
            if first > last {
                break;
            }
            let others: Vec<&[Pt]> = drawn
                .iter()
                .filter(|(k, _)| **k != key)
                .map(|(_, d)| d.as_slice())
                .collect();
            let own_label = labels.get(&key).copied();
            let mut best: Option<(f64, Vec<Pt>, Vec<Pt>)> = None;
            for seg in first..=last.min(line.len() - 2) {
                for way in ways_round(b) {
                    let mut l = line.clone();
                    for (i, p) in way.iter().enumerate() {
                        l.insert(seg + 1 + i, *p);
                    }
                    let d = curve_basis_points(&l);
                    if scene.hit(&d, ends).is_some() {
                        continue;
                    }
                    let c = scene.cost(&d, ends, own_label, &others);
                    if best.as_ref().is_none_or(|(bc, _, _)| c < *bc) {
                        best = Some((c, l, d));
                    }
                }
            }
            let Some((_, l, d)) = best else {
                break;
            };
            line = l;
            drawn.insert(key, d);
        }
        if let Some(p) = lines.get_mut(&key) {
            p.line = line;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edge_through_a_class_goes_round_it_and_keeps_its_square_ends() {
        // A above C, B in between on the straight line from A to C.
        let boxes: HashMap<NodeId, Box4> = [
            (0, [100.0, 0.0, 200.0, 40.0]),
            (1, [100.0, 120.0, 200.0, 160.0]),
            (2, [100.0, 240.0, 200.0, 280.0]),
        ]
        .into_iter()
        .collect();
        let key: RouteKey = (0, 2, None);
        let line = vec![
            (150.0, 40.0),
            (150.0, 54.0),
            (150.0, 74.0),
            (150.0, 206.0),
            (150.0, 226.0),
            (150.0, 240.0),
        ];
        let mut lines: HashMap<RouteKey, Ported> = [(key, Ported { line: line.clone(), ends: [3, 3] })]
            .into_iter()
            .collect();
        detour_all(&mut lines, &boxes, &HashMap::new());
        let out = &lines[&key].line;
        let drawn = curve_basis_points(out);
        let b = boxes[&1];
        assert!(drawn.iter().all(|&p| !within(p, &b, -INSET)), "still through B");
        // Both square runs are untouched.
        assert_eq!(&out[..3], &line[..3]);
        assert_eq!(&out[out.len() - 3..], &line[line.len() - 3..]);
    }
}
