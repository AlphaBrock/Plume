//! Class relationship drawing: edge routing, cardinality labels, and the
//! kind-specific markers (triangle/diamond/arrow) with their orientation.

use crate::parse::{ClassRelation, ClassRelationKind};

use super::super::builder::{curve_basis_path, SvgBuilder};
use super::super::theme::Theme;

/// Draws the relation's path/markers/cardinality glyphs along `clipped` (its
/// route with both ends already on their classes' faces), returning it so
/// the caller can collect a label slot (if any) and resolve every relation
/// label's position in one pass after the loop.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_relation(
    svg: &mut SvgBuilder,
    clipped: &[(f64, f64)],
    rel: &ClassRelation,
    theme: &Theme,
) -> Vec<(f64, f64)> {
    let flow_edge_stroke = &theme.flow_edge_stroke;
    let n = clipped.len();
    let clipped = clipped.to_vec();

    let (dash, mut marker_end, mut marker_start) = style_for(rel.kind, rel.reversed);
    // Two-way relation: `kind` marked the `from` end (reversed), so the mirror
    // marker decorates the `to` end.
    if let Some(to_kind) = rel.to_kind {
        let (_, to_marker, _) = style_for(to_kind, false);
        marker_end = to_marker;
    }
    // A lollipop-interface `()` end draws a socket circle, overriding any
    // kind marker at that end.
    if rel.lollipop_from {
        marker_start = Some("cls-lollipop");
    }
    if rel.lollipop_to {
        marker_end = Some("cls-lollipop");
    }
    let dash_attr = if dash.is_empty() {
        String::new()
    } else {
        format!(" stroke-dasharray=\"{dash}\"")
    };
    let me = match marker_end {
        Some(m) => format!(" marker-end=\"url(#{m})\""),
        None => String::new(),
    };
    let ms = match marker_start {
        Some(m) => format!(" marker-start=\"url(#{m})\""),
        None => String::new(),
    };
    let d = curve_basis_path(&clipped);
    svg.path(
        &d,
        &format!(
            "fill=\"none\" stroke=\"{flow_edge_stroke}\" stroke-width=\"1.5\"{dash_attr}{ms}{me}"
        ),
    );

    // Where each end's square run gives way to the rest of the edge: the
    // multiplicity goes on the other side of the run from it.
    let beyond = |k: usize| clipped[k.min(n - 1)];
    if let Some(card) = &rel.from_card {
        let way = (clipped[0], clipped[1], beyond(3));
        draw_card(svg, way, card, marker_start.is_some(), theme);
    }
    if let Some(card) = &rel.to_card {
        let way = (clipped[n - 1], clipped[n - 2], clipped[n.saturating_sub(4)]);
        draw_card(svg, way, card, marker_end.is_some(), theme);
    }

    clipped
}

/// Length a class marker (triangle, diamond, arrow, socket) takes along its
/// edge: the markers scale with the 1.5px stroke, so a 14-16 unit marker
/// runs about 21-24px in from the box.
const MARKER_REACH: f64 = 24.0;
/// Room kept between a multiplicity and its edge, and between it and the
/// marker or box behind it.
const CARD_GAP: f64 = 4.0;
const CARD_FONT: f64 = 11.0;

/// Where a multiplicity sits: its centre, beside the edge near `end` (the
/// point on the box boundary; `toward` is the next waypoint, the edge's
/// direction there). It clears the marker along the edge and the line
/// across it by its own half width or height, whichever faces that way,
/// so even a long `0..*` beside a vertical edge stays off the line. It goes
/// on the side the edge does not bend to on its way to `beyond`.
fn card_centre(
    (end, toward, beyond): ((f64, f64), (f64, f64), (f64, f64)),
    text: &str,
    marked: bool,
) -> (f64, f64) {
    let dx = toward.0 - end.0;
    let dy = toward.1 - end.1;
    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
    let (ux, uy) = (dx / len, dy / len);
    let (mut px, mut py) = (-uy, ux);
    if (beyond.0 - end.0) * px + (beyond.1 - end.1) * py > 1.0 {
        (px, py) = (-px, -py);
    }
    let (hw, hh) = (
        crate::svg::metrics::text_width(text, 7.0, CARD_FONT) / 2.0,
        CARD_FONT / 2.0,
    );
    // Half the label's extent along a unit direction.
    let reach = |x: f64, y: f64| x.abs() * hw + y.abs() * hh;
    let along = if marked { MARKER_REACH } else { CARD_GAP * 2.0 } + reach(ux, uy);
    let across = CARD_GAP + reach(px, py);
    (
        end.0 + ux * along + px * across,
        end.1 + uy * along + py * across,
    )
}

/// Draw a small multiplicity label near an edge endpoint (see [`card_centre`]).
fn draw_card(
    svg: &mut SvgBuilder,
    way: ((f64, f64), (f64, f64), (f64, f64)),
    text: &str,
    marked: bool,
    theme: &Theme,
) {
    let fg = &theme.fg;
    let (x, y) = card_centre(way, text, marked);
    svg.text(
        x,
        y + 4.0,
        &format!("text-anchor=\"middle\" fill=\"{fg}\" font-size=\"11\""),
        text,
    );
}

/// Returns `(dash, marker_end, marker_start)`. Each relation kind carries a
/// single decorated marker (triangle/diamond/arrow); composition/aggregation
/// draw only the diamond — no arrowhead at the far end, matching upstream. The
/// marker sits at the `from` end (`marker-start`) for reversed tokens, else at
/// the `to` end (`marker-end`). The markers' `orient="auto-start-reverse"`
/// makes them point into their node at whichever end they land.
fn style_for(
    k: ClassRelationKind,
    reversed: bool,
) -> (&'static str, Option<&'static str>, Option<&'static str>) {
    use ClassRelationKind::*;
    let (dash, marker) = match k {
        Inheritance => ("", Some("cls-triangle")),
        Realization => ("4 3", Some("cls-triangle")),
        Composition => ("", Some("cls-diamond-filled")),
        Aggregation => ("", Some("cls-diamond-open")),
        Association => ("", Some("cls-arrow")),
        Dependency => ("4 3", Some("cls-arrow")),
        Link => ("", None),
        LinkDashed => ("4 3", None),
    };
    if reversed {
        (dash, None, marker)
    } else {
        (dash, marker, None)
    }
}

pub(super) fn define_markers(svg: &mut SvgBuilder, theme: &Theme) {
    let flow_edge_stroke = &theme.flow_edge_stroke;
    // Hollow markers take the page background, not white, so they stay
    // hollow on a dark theme.
    let bg = &theme.bg;
    // Triangle (hollow) for inheritance/realization — drawn at the parent end
    let triangle = format!(
        "<marker id=\"cls-triangle\" viewBox=\"0 0 12 12\" refX=\"11\" refY=\"6\" \
         markerWidth=\"14\" markerHeight=\"14\" orient=\"auto-start-reverse\">\
         <path d=\"M0 0 L11 6 L0 12 Z\" fill=\"{bg}\" stroke=\"{flow_edge_stroke}\" stroke-width=\"1.5\"/>\
         </marker>"
    );
    // refX sits at the node-side tip (x=16) so the diamond body extends
    // outward along the edge, not backward into the node box (which would hide
    // it behind the node fill). orient="auto-start-reverse" keeps that tip
    // pointing into its node at whichever end the marker lands.
    let diamond_filled = format!(
        "<marker id=\"cls-diamond-filled\" viewBox=\"0 0 16 8\" refX=\"16\" refY=\"4\" \
         markerWidth=\"16\" markerHeight=\"8\" orient=\"auto-start-reverse\">\
         <path d=\"M0 4 L8 0 L16 4 L8 8 Z\" fill=\"{flow_edge_stroke}\" stroke=\"{flow_edge_stroke}\"/>\
         </marker>"
    );
    let diamond_open = format!(
        "<marker id=\"cls-diamond-open\" viewBox=\"0 0 16 8\" refX=\"16\" refY=\"4\" \
         markerWidth=\"16\" markerHeight=\"8\" orient=\"auto-start-reverse\">\
         <path d=\"M0 4 L8 0 L16 4 L8 8 Z\" fill=\"{bg}\" stroke=\"{flow_edge_stroke}\" stroke-width=\"1.5\"/>\
         </marker>"
    );
    // Lollipop interface socket — a hollow circle just off the interface end.
    let lollipop = format!(
        "<marker id=\"cls-lollipop\" viewBox=\"0 0 12 12\" refX=\"11\" refY=\"6\" \
         markerWidth=\"14\" markerHeight=\"14\" orient=\"auto-start-reverse\">\
         <circle cx=\"6\" cy=\"6\" r=\"5\" fill=\"{bg}\" stroke=\"{flow_edge_stroke}\" stroke-width=\"1.5\"/>\
         </marker>"
    );
    svg.defs_raw(&triangle);
    svg.def_arrow_marker("cls-arrow", flow_edge_stroke, 10, 10);
    svg.defs_raw(&diamond_filled);
    svg.defs_raw(&diamond_open);
    svg.defs_raw(&lollipop);
}

#[cfg(test)]
mod tests {
    use super::super::super::theme::Theme;
    use super::super::render;
    use crate::parse::{parse, ClassDiagram, Diagram};

    fn build(s: &str) -> ClassDiagram {
        match parse(s).unwrap() {
            Diagram::Class(c) => c,
            _ => panic!("not class"),
        }
    }

    /// Bounds `(x0, y0, x1, y1)` of the opaque background rect drawn directly
    /// before the `text-anchor=middle` label for `id`.
    fn label_bg_box(svg: &str, id: &str) -> (f64, f64, f64, f64) {
        let text = svg.find(&format!(">{id}</text>")).unwrap();
        let rect_open = svg[..text].rfind("<rect ").unwrap();
        let rect_end = rect_open + svg[rect_open..].find("/>").unwrap();
        let tag = &svg[rect_open..rect_end];
        let grab = |attr: &str| {
            let s = tag.find(attr).unwrap() + attr.len();
            let e = s + tag[s..].find('"').unwrap();
            tag[s..e].parse::<f64>().unwrap()
        };
        let (x, y, w, h) = (
            grab("x=\""),
            grab("y=\""),
            grab("width=\""),
            grab("height=\""),
        );
        (x, y, x + w, y + h)
    }

    #[test]
    fn non_opposite_pair_labels_do_not_overlap() {
        // Two unrelated relations (A->X, B->X — not a reversed pair) whose
        // natural midpoints land at the same row; without the general
        // overlap-avoidance pass their opaque label backgrounds would occlude
        // one another.
        let d = build("classDiagram\nA --> X : alpha label here\nB --> X : beta label here\n");
        let svg = render(&d, &Theme::default());
        let (ax0, ay0, ax1, ay1) = label_bg_box(&svg, "alpha label here");
        let (bx0, by0, bx1, by1) = label_bg_box(&svg, "beta label here");
        let overlap = ax0 < bx1 && bx0 < ax1 && ay0 < by1 && by0 < ay1;
        assert!(
            !overlap,
            "label backgrounds overlap: alpha ({ax0},{ay0},{ax1},{ay1}) vs beta ({bx0},{by0},{bx1},{by1})",
        );
    }

    #[test]
    fn renders_inheritance() {
        let d = build("classDiagram\nAnimal <|-- Dog\nclass Animal {\n+name\n+eat()\n}\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains(">Animal<"));
        assert!(svg.contains(">Dog<"));
        assert!(svg.contains("cls-triangle"));
    }

    #[test]
    fn cardinality_labels_render_without_corrupting_names() {
        let d = build("classDiagram\nCustomer \"1\" --> \"*\" Order\n");
        let svg = render(&d, &Theme::default());
        // Class names stay clean, and multiplicities appear as their own labels.
        assert!(svg.contains(">Customer<"));
        assert!(svg.contains(">Order<"));
        assert!(!svg.contains("Customer &quot;"));
        assert!(svg.contains(">1<"));
        assert!(svg.contains(">*<"));
    }

    #[test]
    fn composition_has_diamond() {
        let d = build("classDiagram\nCar *-- Wheel\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.contains("cls-diamond-filled"));
        // No spurious arrowhead at the far (non-diamond) end. The marker is
        // still defined in <defs>; it must not be referenced on the edge.
        assert!(!svg.contains("url(#cls-arrow)"));
    }

    #[test]
    fn reversed_inheritance_marks_the_from_end() {
        // `Animal <|-- Dog`: triangle belongs at Animal (the `from`/parent),
        // drawn via marker-start, not marker-end.
        let d = build("classDiagram\nAnimal <|-- Dog\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.contains("marker-start=\"url(#cls-triangle)\""));
        assert!(!svg.contains("marker-end=\"url(#cls-triangle)\""));
    }

    #[test]
    fn forward_inheritance_marks_the_to_end() {
        // `Dog --|> Animal`: triangle at Animal (the `to`/parent) via marker-end.
        let d = build("classDiagram\nDog --|> Animal\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.contains("marker-end=\"url(#cls-triangle)\""));
        assert!(!svg.contains("marker-start=\"url(#cls-triangle)\""));
    }

    #[test]
    fn lollipop_interface_draws_socket_circle() {
        // `bar ()-- foo`: socket circle at the `from` (bar) end via marker-start,
        // and the class name stays clean.
        let d = build("classDiagram\nbar ()-- foo\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.contains(">bar<"));
        assert!(!svg.contains("bar ()"));
        assert!(svg.contains("marker-start=\"url(#cls-lollipop)\""));

        // `foo --() baz`: socket circle at the `to` (baz) end via marker-end.
        let d = build("classDiagram\nfoo --() baz\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.contains("marker-end=\"url(#cls-lollipop)\""));
    }

    #[test]
    fn two_way_relation_marks_both_ends() {
        // `Animal <|--|> Zebra`: triangle at both ends, no phantom class.
        let d = build("classDiagram\nAnimal <|--|> Zebra\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.contains(">Animal<"));
        assert!(svg.contains(">Zebra<"));
        assert!(svg.contains("marker-start=\"url(#cls-triangle)\""));
        assert!(svg.contains("marker-end=\"url(#cls-triangle)\""));
    }

    #[test]
    fn forward_composition_puts_diamond_at_to_end() {
        // `A --* B`: filled diamond belongs at B (the `to`/whole) via marker-end.
        let d = build("classDiagram\nA --* B\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.contains("marker-end=\"url(#cls-diamond-filled)\""));
        assert!(!svg.contains("marker-start"));
        assert!(!svg.contains("url(#cls-arrow)"));
    }

    #[test]
    fn reversed_aggregation_puts_hollow_diamond_at_from_end() {
        // `A o-- B`: hollow diamond belongs at A (the `from`/whole) via marker-start.
        let d = build("classDiagram\nA o-- B\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.contains("marker-start=\"url(#cls-diamond-open)\""));
        assert!(!svg.contains("marker-end"));
        assert!(!svg.contains("url(#cls-arrow)"));
    }

    #[test]
    fn forward_aggregation_puts_hollow_diamond_at_to_end() {
        // `A --o B`: hollow diamond belongs at B (the `to`/whole) via marker-end.
        let d = build("classDiagram\nA --o B\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.contains("marker-end=\"url(#cls-diamond-open)\""));
        assert!(!svg.contains("marker-start"));
        assert!(!svg.contains("url(#cls-arrow)"));
    }

    #[test]
    fn diamond_markers_anchor_at_node_side_tip() {
        // The diamond's refX must sit at its node-side tip (x=16, matching the
        // 16-wide viewBox) so the body extends outward along the edge instead of
        // backward into the node box, where the node fill would hide it.
        let d = build("classDiagram\nCar *-- Wheel\nLibrary o-- Book\n");
        let svg = render(&d, &Theme::default());
        assert!(svg.contains("<marker id=\"cls-diamond-filled\" viewBox=\"0 0 16 8\" refX=\"16\""));
        assert!(svg.contains("<marker id=\"cls-diamond-open\" viewBox=\"0 0 16 8\" refX=\"16\""));
    }
}
