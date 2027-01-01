//! 把画布列成精简清单：形状、文字、画框、连接关系和评论。不含图片数据、手画的点。

use serde_json::{Map, Value, json};

use crate::whiteboard::core::model::{Element, Kind, StrokeStyle, Vec2};
use crate::whiteboard::render::formula;

use super::paper;

/// 每一类最多列多少个
const MAX_ITEMS: usize = 300;
/// 线头没有连着形状时，离形状多近算是指着它
const NEAR: f32 = 8.;

pub(super) fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Rectangle => "rectangle",
        Kind::Ellipse => "ellipse",
        Kind::Diamond => "diamond",
        Kind::Line => "line",
        Kind::Arrow => "arrow",
        Kind::Draw => "freehand",
        Kind::Text => "text",
        Kind::Sticky => "sticky",
        Kind::Frame => "group",
        Kind::Image => "image",
        Kind::Comment => "comment",
    }
}

/// 线头连着谁：绑定的，没绑定时是指着的最小的那个
fn end_of<'a>(bind: Option<&str>, point: Vec2, elements: &[&'a Element]) -> Option<&'a str> {
    if let Some(id) = bind {
        return elements.iter().find(|element| element.id == id).map(|element| element.id.as_str());
    }
    elements
        .iter()
        .filter(|element| element.kind.is_container() || matches!(element.kind, Kind::Frame | Kind::Image | Kind::Text))
        .filter(|element| element.aabb().expanded(NEAR).contains(point))
        .min_by(|a, b| (a.aabb().w * a.aabb().h).total_cmp(&(b.aabb().w * b.aabb().h)))
        .map(|element| element.id.as_str())
}

fn push(out: &mut Map<String, Value>, key: &str, mut items: Vec<Value>) {
    if items.is_empty() {
        return;
    }
    if items.len() > MAX_ITEMS {
        out.insert(format!("{key}_total"), json!(items.len()));
        items.truncate(MAX_ITEMS);
    }
    out.insert(key.into(), Value::Array(items));
}

/// 一块白板的清单。没有的类别不写。
pub fn outline(elements: &[Element]) -> Map<String, Value> {
    let drawn: Vec<&Element> = elements.iter().filter(|element| element.kind != Kind::Comment).collect();
    let (mut nodes, mut links, mut comments, mut freehand) = (Vec::new(), Vec::new(), Vec::new(), 0usize);
    for element in elements {
        match element.kind {
            Kind::Draw => freehand += 1,
            Kind::Comment => {
                let mut item = json!({ "text": element.text });
                if let Some(on) = &element.on {
                    item["on"] = json!(on.id);
                }
                if !element.replies.is_empty() {
                    item["replies"] = json!(element.replies.iter().map(|reply| &reply.text).collect::<Vec<_>>());
                }
                if element.resolved {
                    item["resolved"] = json!(true);
                }
                comments.push(item);
            }
            kind if kind.is_linear() => {
                let points = element.absolute_points();
                let (Some(first), Some(last)) = (points.first(), points.last()) else { continue };
                let bound = |bind: &'_ Option<crate::whiteboard::core::model::Bind>| bind.as_ref().map(|bind| bind.id.clone());
                let (start, end) = (bound(&element.start_bind), bound(&element.end_bind));
                let mut item = json!({
                    "id": element.id,
                    "from": end_of(start.as_deref(), *first, &drawn),
                    "to": end_of(end.as_deref(), *last, &drawn),
                });
                if !element.text.is_empty() {
                    item["label"] = json!(element.text);
                }
                if let Some(head) = element.start_head {
                    item["start_head"] = json!(head.name());
                }
                item["end_head"] = element.end_head.map_or(Value::Null, |head| json!(head.name()));
                if element.style.stroke_style != StrokeStyle::Solid {
                    item["dashed"] = json!(true);
                }
                links.push(item);
            }
            // 节点里的公式写在节点上，不另列一项
            Kind::Image if formula::source(element).is_some() && formula::host(element, elements).is_some() => {}
            _ => {
                let area = element.aabb();
                let tex = formula::source(element);
                let kind = if tex.is_some() { "formula" } else { kind_name(element.kind) };
                let mut item = json!({ "id": element.id, "kind": kind });
                if let Some(form) = element.form() {
                    item["shape"] = json!(form.name());
                }
                if let Some(tex) = tex.or_else(|| formula::source(formula::inside(element, elements)?)) {
                    item["tex"] = json!(tex);
                }
                if !element.text.is_empty() {
                    item["text"] = json!(element.text);
                }
                item["box"] = json!([area.x.round() as i64, area.y.round() as i64, area.w.round() as i64, area.h.round() as i64]);
                if let Some(mm) = paper::width(element) {
                    item["print_width_mm"] = json!((f64::from(mm) * 10.).round() / 10.);
                }
                if let Some(frame) = &element.frame {
                    item["group"] = json!(frame);
                }
                if let Some(fill) = element.style.background.filter(|_| element.kind != Kind::Frame) {
                    item["fill"] = json!(fill.hex());
                }
                nodes.push(item);
            }
        }
    }
    let mut out = Map::new();
    push(&mut out, "nodes", nodes);
    push(&mut out, "connections", links);
    push(&mut out, "comments", comments);
    if freehand > 0 {
        out.insert("freehand_strokes".into(), json!(freehand));
    }
    out
}
