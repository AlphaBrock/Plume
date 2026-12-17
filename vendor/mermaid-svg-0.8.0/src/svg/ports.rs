//! Edge ends spread along node faces, for the renderers that clip a route to
//! its end boxes (class, ER). Clipping each end where the line from the
//! node's centre to the next waypoint leaves the box puts the ends of edges
//! coming in from nearby directions almost on top of each other, and their
//! markers (crow's feet, triangles, diamonds) then overlap. Here the ends on
//! one face are ordered as their edges arrive, kept at least a marker's width
//! apart, and each end leaves its face square: the route runs straight out
//! along the face's normal before it turns, so the marker sits upright on
//! the box.

use std::collections::HashMap;

use super::geometry::clip_rect_ends;
use crate::sugiyama::{NodeId, RouteKey};

type Pt = (f64, f64);

/// A route with its ends on their boxes' faces. `ends` counts the points at
/// each end that belong to its square run out of the face (the end point
/// itself included), which a later pass must keep.
pub(crate) struct Ported {
    pub line: Vec<Pt>,
    pub ends: [usize; 2],
}

/// The face of box `b` an edge heading for `q` leaves through: 0 top,
/// 1 right, 2 bottom, 3 left. A layered layout runs its edges across the
/// layers, so a face across the flow (`vertical`: top and bottom) is taken
/// whenever `q` lies beyond the box that way; only an edge to something
/// beside the box leaves through a side. Plain clipping would send a steep
/// edge out of a wide box's side, squeezed past the box next to it.
fn face(q: Pt, b: [f64; 4], vertical: bool) -> usize {
    let across = |lo: f64, hi: f64, v: f64, before: usize, after: usize| {
        if v < lo {
            Some(before)
        } else if v > hi {
            Some(after)
        } else {
            None
        }
    };
    let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
    let (flow, side) = if vertical {
        (across(b[1], b[3], q.1, 0, 2), if q.0 < cx { 3 } else { 1 })
    } else {
        (across(b[0], b[2], q.0, 3, 1), if q.1 < cy { 0 } else { 2 })
    };
    flow.unwrap_or(side)
}

/// Where the ray from box `b`'s centre toward `q` meets the line of face
/// `f`, along that face (unclamped).
fn aim(f: usize, q: Pt, b: [f64; 4]) -> f64 {
    let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
    let (dx, dy) = (q.0 - cx, q.1 - cy);
    match f {
        0 | 2 => {
            let y = if f == 0 { b[1] } else { b[3] };
            if dy.abs() < 1e-9 { cx } else { cx + dx * (y - cy) / dy }
        }
        _ => {
            let x = if f == 3 { b[0] } else { b[2] };
            if dx.abs() < 1e-9 { cy } else { cy + dy * (x - cx) / dx }
        }
    }
}

fn normal(f: usize) -> Pt {
    [(0.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)][f]
}

/// Where along face `f` of `b` a point sits, and the face's extent.
fn along(f: usize, p: Pt, b: [f64; 4]) -> (f64, f64, f64) {
    if f.is_multiple_of(2) {
        (p.0, b[0], b[2])
    } else {
        (p.1, b[1], b[3])
    }
}

fn on_face(f: usize, t: f64, b: [f64; 4]) -> Pt {
    match f {
        0 => (t, b[1]),
        1 => (b[2], t),
        2 => (t, b[3]),
        _ => (b[0], t),
    }
}

/// Positions for `want` (sorted) on `[lo, hi]`, each as near its wish as
/// keeps every two at least `gap` apart; evenly spread when they cannot be.
fn spread(want: &[f64], lo: f64, hi: f64, gap: f64) -> Vec<f64> {
    let k = want.len();
    if k == 0 {
        return Vec::new();
    }
    if k > 1 && (hi - lo) < gap * (k - 1) as f64 {
        let step = (hi - lo) / (k - 1) as f64;
        return (0..k).map(|i| lo + step * i as f64).collect();
    }
    let mut p: Vec<f64> = want.iter().map(|w| w.clamp(lo, hi)).collect();
    for i in 1..k {
        p[i] = p[i].max(p[i - 1] + gap);
    }
    if p[k - 1] > hi {
        p[k - 1] = hi;
        for i in (0..k - 1).rev() {
            p[i] = p[i].min(p[i + 1] - gap);
        }
    }
    p
}

struct End {
    key: RouteKey,
    start: bool,
    node: NodeId,
    face: usize,
    /// Where the plain clip would put it along the face.
    want: f64,
    /// Where its edge comes from along the face (for the order).
    from: f64,
}

/// Every route in `routes` (node centre to node centre, through its
/// waypoints) with its ends on their boxes (`boxes`, `[x0, y0, x1, y1]`),
/// spread along each face at least `gap` apart and run out square for up to
/// `lead`. `vertical` says the layers stack top to bottom (TB/BT). A
/// self-loop keeps its plain clip.
pub(crate) fn spread_ends(
    routes: &HashMap<RouteKey, Vec<Pt>>,
    boxes: &HashMap<NodeId, [f64; 4]>,
    vertical: bool,
    gap: f64,
    lead: f64,
) -> HashMap<RouteKey, Ported> {
    let size = |u: NodeId| boxes.get(&u).map(|b| (b[2] - b[0], b[3] - b[1]));
    let mut ends: Vec<End> = Vec::new();
    for (&key, r) in routes {
        let (u, v, _) = key;
        if u == v || r.len() < 2 {
            continue;
        }
        for (node, toward, start) in [(u, r[1], true), (v, r[r.len() - 2], false)] {
            let Some(b) = boxes.get(&node) else {
                continue;
            };
            let f = face(toward, *b, vertical);
            ends.push(End {
                key,
                start,
                node,
                face: f,
                want: aim(f, toward, *b),
                from: along(f, toward, *b).0,
            });
        }
    }
    // Ports, by (route, which end).
    let mut ports: HashMap<(RouteKey, bool), (Pt, Pt)> = HashMap::new();
    let mut groups: HashMap<(NodeId, usize), Vec<&End>> = HashMap::new();
    for e in &ends {
        groups.entry((e.node, e.face)).or_default().push(e);
    }
    for ((node, f), mut group) in groups {
        let b = boxes[&node];
        group.sort_by(|a, c| {
            a.from
                .total_cmp(&c.from)
                .then(a.want.total_cmp(&c.want))
                .then(a.key.cmp(&c.key))
                .then(a.start.cmp(&c.start))
        });
        let (_, lo, hi) = along(f, (0.0, 0.0), b);
        let margin = (gap / 2.0).min((hi - lo) / 4.0);
        let mut want: Vec<f64> = group.iter().map(|e| e.want).collect();
        // Spreading keeps the order; wishes out of order (an edge from the
        // left landing right of one from the right) would cross.
        for i in 1..want.len() {
            want[i] = want[i].max(want[i - 1]);
        }
        let at = spread(&want, lo + margin, hi - margin, gap);
        for (e, t) in group.iter().zip(at) {
            ports.insert((e.key, e.start), (on_face(f, t, b), normal(f)));
        }
    }

    let mut out = HashMap::new();
    for (&key, r) in routes {
        let (u, v, _) = key;
        if r.len() < 2 {
            continue;
        }
        let (Some(su), Some(sv)) = (size(u), size(v)) else {
            continue;
        };
        if u == v {
            out.insert(
                key,
                Ported {
                    line: clip_rect_ends(r, su, sv),
                    ends: [1, 1],
                },
            );
            continue;
        }
        let inner = &r[1..r.len() - 1];
        let run = |port: Option<&(Pt, Pt)>, next: Pt| -> Vec<Pt> {
            let Some(&(p, n)) = port else {
                return Vec::new();
            };
            // As far out as the next waypoint lies ahead of the face.
            let ahead = (next.0 - p.0) * n.0 + (next.1 - p.1) * n.1;
            let mut v = vec![p];
            if ahead > lead * 1.5 {
                v.push((p.0 + n.0 * lead * 0.4, p.1 + n.1 * lead * 0.4));
                v.push((p.0 + n.0 * lead, p.1 + n.1 * lead));
            } else if ahead > lead * 0.6 {
                // Two points on the normal keep the drawn curve straight
                // through the first one, under the marker.
                v.push((p.0 + n.0 * ahead * 0.3, p.1 + n.1 * ahead * 0.3));
                v.push((p.0 + n.0 * ahead * 0.6, p.1 + n.1 * ahead * 0.6));
            }
            v
        };
        let first = run(ports.get(&(key, true)), r[1]);
        let mut last = run(ports.get(&(key, false)), r[r.len() - 2]);
        if first.is_empty() || last.is_empty() {
            out.insert(
                key,
                Ported {
                    line: clip_rect_ends(r, su, sv),
                    ends: [1, 1],
                },
            );
            continue;
        }
        last.reverse();
        let ends = [first.len(), last.len()];
        let mut line = first;
        line.extend_from_slice(inner);
        line.extend(last);
        out.insert(key, Ported { line, ends });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spread_keeps_wishes_apart_and_inside() {
        assert_eq!(spread(&[50.0], 0.0, 100.0, 30.0), vec![50.0]);
        assert_eq!(spread(&[40.0, 50.0], 0.0, 100.0, 30.0), vec![40.0, 70.0]);
        // Pushed past the end, they back off from it.
        assert_eq!(spread(&[90.0, 95.0], 0.0, 100.0, 30.0), vec![70.0, 100.0]);
        // No room for the gap: evenly spread.
        assert_eq!(spread(&[5.0, 6.0, 7.0], 0.0, 20.0, 30.0), vec![0.0, 10.0, 20.0]);
    }

    #[test]
    fn two_edges_into_one_face_land_a_gap_apart_and_leave_square() {
        // Two sources above-left of one target: plain clips land 4px apart.
        let boxes: HashMap<NodeId, [f64; 4]> = [
            (0, [0.0, 0.0, 60.0, 30.0]),
            (1, [20.0, -10.0, 80.0, 20.0]),
            (2, [100.0, 200.0, 220.0, 240.0]),
        ]
        .into_iter()
        .collect();
        let routes: HashMap<RouteKey, Vec<Pt>> = [
            ((0, 2, None), vec![(30.0, 15.0), (160.0, 220.0)]),
            ((1, 2, None), vec![(50.0, 5.0), (160.0, 220.0)]),
        ]
        .into_iter()
        .collect();
        let out = spread_ends(&routes, &boxes, true, 30.0, 40.0);
        let a = out[&(0, 2, None)].line.last().copied().unwrap();
        let b = out[&(1, 2, None)].line.last().copied().unwrap();
        assert!((a.1 - 200.0).abs() < 1e-9 && (b.1 - 200.0).abs() < 1e-9, "both on the top face");
        assert!((a.0 - b.0).abs() >= 30.0 - 1e-9, "{a:?} {b:?}");
        // The last run comes straight down onto the face.
        let l = &out[&(0, 2, None)].line;
        let before = l[l.len() - 2];
        assert!((before.0 - a.0).abs() < 1e-9 && before.1 < a.1);
    }
}
