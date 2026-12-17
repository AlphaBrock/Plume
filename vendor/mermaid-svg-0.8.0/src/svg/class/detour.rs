//! Relations kept off the classes they do not join. The layout routes an
//! edge through the gaps between layers, but the last run into an end (from
//! a label, or the bend of the drawn curve) can still cut across a class
//! beside that end. Such an edge gets one extra waypoint beside the class it
//! crosses — the place that clears every class at the least extra length.

use std::collections::HashMap;

use crate::svg::builder::curve_basis_points;
use crate::svg::geometry::clip_rect_ends;
use crate::sugiyama::{NodeId, RouteKey};

type Pt = (f64, f64);

/// How far a detour waypoint sits from the class it goes round.
const CLEAR: f64 = 18.0;
/// A sample this far inside a class counts as running through it (a curve
/// meeting its own end's face lands on the border).
const INSET: f64 = 3.0;

fn drawn(route: &[Pt], from: Pt, to: Pt) -> Vec<Pt> {
    curve_basis_points(&clip_rect_ends(route, from, to))
}

/// The first class (by index) that `samples` run through, other than `ends`.
fn crossed(samples: &[Pt], ends: [NodeId; 2], boxes: &[(NodeId, [f64; 4])]) -> Option<usize> {
    boxes.iter().position(|&(u, b)| {
        !ends.contains(&u)
            && samples.iter().any(|&(x, y)| {
                x > b[0] + INSET && x < b[2] - INSET && y > b[1] + INSET && y < b[3] - INSET
            })
    })
}

fn length(pts: &[Pt]) -> f64 {
    pts.windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum()
}

/// Steer every non-loop route in `routes` round the classes it crosses.
/// `pos` and `sizes` give each class's centre and size; a route keeps every
/// point it had (its label stays on its own waypoint), and gains at most a
/// few new ones.
pub(super) fn detour_all(
    routes: &mut HashMap<RouteKey, Vec<Pt>>,
    pos: &HashMap<NodeId, Pt>,
    sizes: &[(f64, f64)],
) {
    let mut boxes: Vec<(NodeId, [f64; 4])> = pos
        .iter()
        .map(|(&u, &(x, y))| {
            let (w, h) = sizes[u as usize];
            (u, [x - w / 2.0, y - h / 2.0, x + w / 2.0, y + h / 2.0])
        })
        .collect();
    boxes.sort_by_key(|&(u, _)| u);
    let mut keys: Vec<RouteKey> = routes.keys().copied().collect();
    keys.sort_unstable();
    for key in keys {
        let (u, v, _) = key;
        if u == v {
            continue;
        }
        let (su, sv) = (sizes[u as usize], sizes[v as usize]);
        let Some(mut route) = routes.get(&key).cloned() else {
            continue;
        };
        if route.len() < 2 {
            continue;
        }
        // A few rounds: going round one class may meet another.
        for _ in 0..3 {
            let Some(hit) = crossed(&drawn(&route, su, sv), [u, v], &boxes) else {
                break;
            };
            let b = boxes[hit].1;
            let (cx, cy) = ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0);
            // Insert on the route segment passing nearest the class.
            let seg = (0..route.len() - 1)
                .min_by(|&i, &j| {
                    let d = |k: usize| {
                        let (a, c) = (route[k], route[k + 1]);
                        let (dx, dy) = (c.0 - a.0, c.1 - a.1);
                        let t = (((cx - a.0) * dx + (cy - a.1) * dy) / (dx * dx + dy * dy).max(1e-9))
                            .clamp(0.0, 1.0);
                        (a.0 + dx * t - cx).hypot(a.1 + dy * t - cy)
                    };
                    d(i).total_cmp(&d(j))
                })
                .unwrap_or(0);
            let (x0, y0, x1, y1) = (b[0] - CLEAR, b[1] - CLEAR, b[2] + CLEAR, b[3] + CLEAR);
            let candidates = [
                (x0, y0),
                (x1, y0),
                (x0, y1),
                (x1, y1),
                (x0, cy),
                (x1, cy),
                (cx, y0),
                (cx, y1),
            ];
            let best = candidates
                .iter()
                .map(|&c| {
                    let mut r = route.clone();
                    r.insert(seg + 1, c);
                    r
                })
                .filter(|r| crossed(&drawn(r, su, sv), [u, v], &boxes).is_none())
                .min_by(|a, b| length(a).total_cmp(&length(b)));
            match best {
                Some(r) => route = r,
                None => break,
            }
        }
        routes.insert(key, route);
    }
}
