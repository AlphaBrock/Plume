//! Shorter ways out of a composite's frame. A transition from (or to) a
//! composite is laid out to a state inside it and cut where it meets the
//! frame, so it leaves wherever that inner state sits: a transition back up
//! to a state above a tall composite would start at the frame's bottom and
//! run its whole height alongside it. Here such an end moves to the place on
//! the frame's border with the shortest clear way to the rest of the route,
//! leaving the frame square, and keeping the route's label waypoint.

use std::collections::HashMap;

use crate::parse::StateDiagram;

type Pt = (f64, f64);

/// How far a moved end runs straight out of the frame before it turns.
const LEAD: f64 = 20.0;
/// Spacing of the places tried along each side of a frame.
const STEP: f64 = 8.0;
/// Room kept from a frame's corners.
const CORNER: f64 = 14.0;
/// A moved end has to save at least this much length.
const GAIN: f64 = 30.0;

fn length(pts: &[Pt]) -> f64 {
    pts.windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum()
}

fn inside(p: Pt, b: [f64; 4], inset: f64) -> bool {
    p.0 > b[0] + inset && p.0 < b[2] - inset && p.1 > b[1] + inset && p.1 < b[3] - inset
}

/// The places on a frame's border an end may leave from, with their
/// outward normals. The sides start below the title bar, so an end never
/// leaves through the composite's name.
fn border(f: [f64; 4]) -> Vec<(Pt, Pt)> {
    let mut out = Vec::new();
    let along = |a: f64, b: f64| {
        let mut v = Vec::new();
        let mut t = a + CORNER;
        while t <= b - CORNER {
            v.push(t);
            t += STEP;
        }
        v
    };
    for x in along(f[0], f[2]) {
        out.push(((x, f[1]), (0.0, -1.0)));
        out.push(((x, f[3]), (0.0, 1.0)));
    }
    for y in along(f[1] + super::FRAME_HEADER + super::FRAME_PAD, f[3]) {
        out.push(((f[0], y), (-1.0, 0.0)));
        out.push(((f[2], y), (1.0, 0.0)));
    }
    out
}

/// Whether the straight run `a`→`b` keeps clear: of `own` (the frame it
/// leaves), of every state box, and across no other frame's border.
fn clear(a: Pt, b: Pt, own: [f64; 4], nodes: &[[f64; 4]], frames: &[[f64; 4]]) -> bool {
    let n = (((b.0 - a.0).hypot(b.1 - a.1)) / 4.0).ceil().max(2.0) as usize;
    let samples: Vec<Pt> = (0..=n)
        .map(|k| {
            let t = k as f64 / n as f64;
            (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
        })
        .collect();
    samples.iter().all(|&p| !inside(p, own, -2.0))
        && nodes
            .iter()
            .all(|&nb| samples.iter().all(|&p| !inside(p, nb, -4.0)))
        && frames.iter().all(|&g| {
            let first = inside(samples[0], g, 0.0);
            samples.iter().all(|&p| inside(p, g, 0.0) == first)
        })
}

/// The route `l`, starting on frame `f`, moved to its best way out, or
/// `None` when no move saves [`GAIN`]. Points after `keep` stay as they are.
fn shorter(
    l: &[Pt],
    keep: usize,
    f: [f64; 4],
    nodes: &[[f64; 4]],
    frames: &[[f64; 4]],
) -> Option<Vec<Pt>> {
    let before = length(l);
    let mut best: Option<(f64, Vec<Pt>)> = None;
    for (s, n) in border(f) {
        let out = (s.0 + n.0 * LEAD, s.1 + n.1 * LEAD);
        for k in 1..=keep.min(l.len() - 1) {
            let to = l[k];
            // Never back toward the frame after leaving it.
            if (to.0 - out.0) * n.0 + (to.1 - out.1) * n.1 < 0.0 {
                continue;
            }
            let cost = LEAD + (to.0 - out.0).hypot(to.1 - out.1) + length(&l[k..]);
            if best.as_ref().is_some_and(|(c, _)| *c <= cost) || cost > before - GAIN {
                continue;
            }
            if !clear(out, to, f, nodes, frames) {
                continue;
            }
            let mut route = vec![s, out];
            route.extend_from_slice(&l[k..]);
            best = Some((cost, route));
        }
    }
    best.map(|(_, r)| r)
}

/// Move every transition end on a composite's frame to a shorter way out
/// (see the module notes). `labels` holds each transition's label waypoint,
/// which its route keeps; `nodes` are the state boxes.
pub(super) fn shorten_frame_ends(
    d: &StateDiagram,
    lines: &mut [Option<Vec<Pt>>],
    boxes: &HashMap<String, (f64, f64, f64, f64)>,
    nodes: &[[f64; 4]],
    labels: &[Option<Pt>],
) {
    let frames: Vec<[f64; 4]> = boxes.values().map(|b| [b.0, b.1, b.2, b.3]).collect();
    for (k, tr) in d.transitions.iter().enumerate() {
        if tr.from == tr.to {
            continue;
        }
        let Some(Some(line)) = lines.get_mut(k) else {
            continue;
        };
        for (id, at_end) in [(&tr.from, false), (&tr.to, true)] {
            let Some(b) = boxes.get(id) else {
                continue;
            };
            let f = [b.0, b.1, b.2, b.3];
            let others: Vec<[f64; 4]> = frames.iter().copied().filter(|g| *g != f).collect();
            let mut l = line.clone();
            if at_end {
                l.reverse();
            }
            if l.len() < 2 {
                continue;
            }
            let keep = labels
                .get(k)
                .copied()
                .flatten()
                .and_then(|p| {
                    l.iter()
                        .position(|q| (q.0 - p.0).abs() < 0.5 && (q.1 - p.1).abs() < 0.5)
                })
                .unwrap_or(l.len() - 1);
            if let Some(mut r) = shorter(&l, keep, f, nodes, &others) {
                if at_end {
                    r.reverse();
                }
                *line = r;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_out_of_a_tall_frame_leaves_near_where_it_goes() {
        // A frame 400px tall; the route leaves its bottom-right and runs up
        // beside it to a label waypoint and a state above the frame.
        let f = [100.0, 100.0, 220.0, 500.0];
        let l = vec![(220.0, 480.0), (260.0, 440.0), (260.0, 120.0), (250.0, 60.0), (200.0, 20.0)];
        let label = 3;
        let r = shorter(&l, label, f, &[], &[]).expect("a shorter way out");
        assert!(length(&r) < length(&l) - GAIN);
        // Leaves square from the frame's right side or top, not its bottom.
        let (s, out) = (r[0], r[1]);
        assert!(s.1 < 300.0, "leaves from {s:?}");
        assert!((out.0 - s.0).abs() + (out.1 - s.1).abs() - LEAD < 1e-9);
        // The label waypoint and everything after it stay.
        assert_eq!(&r[r.len() - 2..], &l[label..]);
    }

    #[test]
    fn no_way_out_through_a_state_in_the_way() {
        let f = [100.0, 100.0, 220.0, 500.0];
        let l = vec![(220.0, 480.0), (260.0, 440.0), (260.0, 120.0), (200.0, 20.0)];
        // A state right of the frame along its whole height blocks every
        // shortcut from the right side and the top-right; the result, if
        // any, must still clear it.
        let block = [228.0, 60.0, 250.0, 520.0];
        if let Some(r) = shorter(&l, 3, f, &[block], &[]) {
            for w in r.windows(2).skip(1) {
                assert!(clear(w[0], w[1], f, &[block], &[]) || w[1] == l[2] || w[1] == l[3]);
            }
        }
    }
}
