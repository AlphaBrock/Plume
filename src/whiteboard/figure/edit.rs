//! 局部修改：按元素 id 改字、改样子、挪动、加节点、连线、删除，和整张换配色、换样式。
//! 一组修改要么全做，要么一个都不做；写错了说明是第几条、哪个元素。AI 不写坐标也能加节点：
//! 说放在谁的哪一边，由这里找空地方。用户手画的元素一样能改，锁定的不动。

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::look::{Look, Palette};
use super::spec::{self, Edge, Fields, Outcome, Pen};
use super::{check, paper};
use crate::whiteboard::core::model::{ArrowKind, Bind, Color, Element, Font, Head, Kind, Rect, StrokeStyle, Style, Vec2, vec2};
use crate::whiteboard::core::{layout, tex};
use crate::whiteboard::interaction::editor::Editor;
use crate::whiteboard::mermaid;
use crate::whiteboard::render::{self, formula};

/// 新节点离旁边的形状多远（左右、上下）
const GAP: Vec2 = vec2(56., 40.);
/// 画框被撑大时，离里面的东西多远
const FRAME_MARGIN: f32 = 12.;
/// 一次最多改多少处；挪动、大小最多写到多大
const MAX_CHANGES: usize = 200;
const MAX_SPAN: f32 = 20_000.;
/// 报错时最多列出多少个 id
const LISTED: usize = 30;

const OPS: [&str; 5] = ["set", "move", "add", "connect", "delete"];

/// 一次局部修改
#[derive(Clone, Debug, Default)]
pub struct Edit {
    pub changes: Vec<Value>,
    pub palette: Option<Palette>,
    pub look: Option<Look>,
}

/// 改完之后多了谁、少了谁
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Edited {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// 做完全部修改，算一步撤销；有一条做不了就什么都不改。`palette` 是这张图现在的配色，`role` 按它上色。
pub fn apply(editor: &mut Editor, edit: &Edit, palette: Palette) -> Outcome<Edited> {
    if edit.changes.is_empty() && edit.palette.is_none() && edit.look.is_none() {
        return Err("there is nothing to change: give `changes`, `palette` or `look`".into());
    }
    if edit.changes.len() > MAX_CHANGES {
        return Err(format!("more than {MAX_CHANGES} changes; redraw the figure or split them"));
    }
    editor.revise(|editor| {
        let mut work = Work { editor, palette: edit.palette.unwrap_or(palette), done: Edited::default(), touched: Vec::new() };
        // 先换配色和样式，再做单独的修改：单独写的颜色不会被盖掉
        if let Some(palette) = edit.palette {
            work.repaint(palette)?;
        }
        if let Some(look) = edit.look {
            let all: Vec<String> = work.editor.elements.iter().filter(|element| Look::applies(element)).map(|element| element.id.clone()).collect();
            work.editor.restyle(&all, look);
        }
        for (index, value) in edit.changes.iter().enumerate() {
            work.change(value, index + 1)?;
        }
        work.stretch_frames();
        Ok(work.done)
    })
}

struct Work<'a> {
    editor: &'a mut Editor,
    palette: Palette,
    done: Edited,
    /// 挪过、变大、新加的元素，和它原来（新加的是旁边那个）的中心：画框装不下了要撑大
    touched: Vec<(String, Vec2)>,
}

impl Work<'_> {
    fn change(&mut self, value: &Value, number: usize) -> Outcome<()> {
        let op = value.get("op").and_then(Value::as_str).unwrap_or_default();
        if !OPS.contains(&op) {
            return Err(format!("change {number}: `op` must be one of {}", OPS.join(", ")));
        }
        let name = value.get("id").and_then(Value::as_str);
        let what = name.map_or_else(|| format!("change {number} ({op})"), |id| format!("change {number} ({op} `{id}`)"));
        match op {
            "set" => self.set(value, what),
            "move" => self.shift(value, what),
            "add" => self.add(value, &what),
            "connect" => self.connect(value, &what),
            _ => self.delete(value, what),
        }
    }

    // ---- 查找 ----

    /// 能改的元素
    fn find(&self, id: &str, what: &str) -> Outcome<&Element> {
        let Some(element) = self.editor.element(id) else {
            let known: Vec<&str> =
                self.editor.elements.iter().filter(|element| !matches!(element.kind, Kind::Comment | Kind::Draw)).map(|element| element.id.as_str()).collect();
            let more = if known.len() > LISTED { format!(" and {} more", known.len() - LISTED) } else { String::new() };
            let list = known[..known.len().min(LISTED)].join(", ");
            return Err(format!("{what}: there is no element `{id}` on this whiteboard. Ids: {list}{more}"));
        };
        if element.kind == Kind::Comment {
            return Err(format!("{what}: `{id}` is a comment by the user; comments are not edited with this tool"));
        }
        Ok(element)
    }

    fn free(&self, id: &str, what: &str) -> Outcome<&Element> {
        let element = self.find(id, what)?;
        if element.locked {
            return Err(format!("{what}: `{id}` is locked by the user. Leave it as it is or ask the user to unlock it"));
        }
        Ok(element)
    }

    fn target(&self, fields: &Fields) -> Outcome<Element> {
        let id = fields.string("id")?.ok_or_else(|| format!("{}: `id` is required", fields.what))?;
        self.free(id, &fields.what).cloned()
    }

    fn put(&mut self, element: Element) {
        if let Some(slot) = self.editor.elements.iter_mut().find(|other| other.id == element.id) {
            *slot = element;
        }
    }

    /// 跟着形状走的：里面的公式，细胞膜旁边的名称
    fn partners(&self, element: &Element) -> Vec<String> {
        let formula = formula::inside(element, &self.editor.elements).map(|formula| formula.id.clone());
        let label = format!("{}-label", element.id);
        let named = |other: &&Element| other.id == label && other.groups.iter().any(|group| element.groups.contains(group));
        formula.into_iter().chain(self.editor.elements.iter().find(named).map(|label| label.id.clone())).collect()
    }

    fn has_id(&self, id: &str) -> bool {
        self.editor.element(id).is_some()
    }

    fn unused(&self, id: String) -> String {
        if !self.has_id(&id) {
            return id;
        }
        (2..).map(|number| format!("{id}-{number}")).find(|id| !self.has_id(id)).unwrap_or(id)
    }

    // ---- 各种修改 ----

    fn set(&mut self, value: &Value, what: String) -> Outcome<()> {
        let known = ["op", "id", "label", "text", "tex", "shape", "role", "fill", "stroke", "dashed", "size", "kind", "route", "from", "to"];
        let fields = Fields::of(value, what, &known)?;
        let element = self.target(&fields)?;
        let only = |keys: &[&str], who: &str| match keys.iter().find(|key| fields.get(key).is_some()) {
            Some(key) => Err(format!("{}: `{key}` only applies to {who}", fields.what)),
            None => Ok(()),
        };
        if value.as_object().is_some_and(|map| map.keys().all(|key| matches!(key.as_str(), "op" | "id"))) {
            return Err(format!("{}: say what to set: {}", fields.what, known[2..].join(", ")));
        }
        let label = match (fields.string("label")?, fields.string("text")?, fields.string("tex")?) {
            (None, None, None) => None,
            (Some(text), None, None) | (None, Some(text), None) => Some(spec::breaks(text)),
            (None, None, Some(source)) => Some(format!("${}$", tex::bare(source))),
            _ => return Err(format!("{}: use only one of `label`, `text` and `tex`", fields.what)),
        };
        if element.kind.is_linear() {
            only(&["tex", "shape", "role", "fill", "size"], "shapes")?;
            return self.set_line(element, &fields, label);
        }
        only(&["kind", "route", "from", "to"], "connections")?;
        let id = element.id.clone();
        let center = element.center();
        if let Some(shape) = fields.pick("shape", &spec::NODE_SHAPES[..spec::NODE_SHAPES.len() - 2])? {
            if !element.kind.is_shape() {
                return Err(format!("{}: only boxes, ellipses and other shapes can change `shape`", fields.what));
            }
            let (kind, form) = spec::shape_of(shape);
            self.editor.reshape(std::slice::from_ref(&id), kind, form);
        }
        self.paint(&id, &fields, value)?;
        if let Some(label) = label {
            self.relabel(&id, &label, &fields.what)?;
        }
        if let Some(size) = pair(&fields, "size")? {
            self.resize(&id, size, &fields.what)?;
        }
        self.touched.push((id, center));
        Ok(())
    }

    fn paint(&mut self, id: &str, fields: &Fields, value: &Value) -> Outcome<()> {
        let Some(mut element) = self.editor.element(id).cloned() else { return Ok(()) };
        if fields.get("dashed").is_some() {
            element.style.stroke_style = if fields.flag("dashed")? { StrokeStyle::Dashed } else { StrokeStyle::Solid };
        }
        let colors = ["role", "fill", "stroke"];
        if colors.iter().all(|key| fields.get(key).is_none()) {
            self.put(element);
            return Ok(());
        }
        if matches!(element.kind, Kind::Draw | Kind::Text) || formula::source(&element).is_some() {
            if let Some(key) = ["role", "fill"].iter().find(|key| fields.get(key).is_some()) {
                return Err(format!("{}: `{id}` has no area to fill, so `{key}` does not apply; use `stroke` for its color", fields.what));
            }
        } else if element.kind == Kind::Image {
            return Err(format!("{}: `{id}` is a picture, its colors cannot be changed", fields.what));
        }
        // "none" 是去掉底色
        let clear = fields.get("fill").and_then(Value::as_str).is_some_and(|fill| matches!(fill, "none" | "transparent"));
        let map: Map<String, Value> = value
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| colors.contains(&key.as_str()) && !(clear && *key == "fill"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let map = Value::Object(map);
        let ink = element.text_color;
        Pen::new(self.palette, element.style, Head::Triangle, HashSet::new()).paint(&mut element, &Fields::of(&map, fields.what.clone(), &colors)?, None)?;
        if clear {
            element.style.background = None;
        }
        if matches!(element.kind, Kind::Text | Kind::Draw | Kind::Frame) {
            // 没有框的文字，描边色就是字的颜色
            element.text_color = ink.filter(|_| element.kind == Kind::Frame);
        }
        if let (Some(source), Some(size)) = (formula::source(&element).map(str::to_string), formula::font_size(&element)) {
            element.text_color = None;
            formula::set(&mut element, &source, size).map_err(|error| format!("{}: {error}", fields.what))?;
        }
        self.put(element);
        Ok(())
    }

    /// 换掉写的字或公式。装不下时形状撑大，中心不变。
    fn relabel(&mut self, id: &str, label: &str, what: &str) -> Outcome<()> {
        let Some(mut element) = self.editor.element(id).cloned() else { return Ok(()) };
        let whole = tex::whole(label);
        if let Some(source) = &whole {
            // 先排一遍，写错了说清楚；直接放进形状里会显示成源码
            formula::element("check".into(), 1, source, element.style).map_err(|error| format!("{what}: the formula could not be typeset: {error}"))?;
        }
        if let Some(size) = formula::font_size(&element) {
            let source = whole.ok_or_else(|| format!("{what}: `{id}` is a formula; give its LaTeX in `tex`"))?;
            formula::set(&mut element, &source, size).map_err(|error| format!("{what}: {error}"))?;
            self.put(element);
            return Ok(());
        }
        match element.kind {
            kind if kind.is_shape() => {}
            Kind::Text | Kind::Sticky | Kind::Frame => {
                let text = tex::readable(label);
                if element.kind == Kind::Text && text.trim().is_empty() {
                    return Err(format!("{what}: use `delete` to remove a text"));
                }
                element.text = text;
                self.put(element);
                self.editor.remeasure(id);
                return Ok(());
            }
            _ => return Err(format!("{what}: `{id}` cannot hold text")),
        }
        // 细胞膜的名称写在旁边
        if check::is_membrane(&element)
            && let Some(name) = self.partners(&element).into_iter().find(|name| *name == format!("{id}-label"))
        {
            return self.relabel(&name, label, what);
        }
        if let Some((old, ink)) = formula::inside(&element, &self.editor.elements).map(|formula| (formula.id.clone(), formula.style.stroke)) {
            // 换成字、换一条公式，颜色都照旧
            element.text_color = Some(ink).filter(|ink| *ink != element.style.stroke);
            self.editor.elements.retain(|other| other.id != old);
        }
        let mut parts = mermaid::label_shape(Element { text: String::new(), ..element.clone() }, false, label, element.style, render::measure).into_iter();
        let Some(drawn) = parts.next() else { return Ok(()) };
        let center = element.center();
        (element.text, element.text_color) = (drawn.text, drawn.text_color);
        // 大块的区域、手画得宽松的形状不缩
        let (least, most) = (element.width, element.width.max(drawn.width));
        let low = element.height;
        let inner = parts.next();
        // 加宽会挤到旁边的形状时少加一点，多折几行
        let shares: &[f32] = if inner.is_some() { &[1.] } else { &[1., 0.75, 0.5, 0.25, 0.] };
        for share in shares {
            element.width = least + (most - least) * share;
            element.height = low.max(if *share == 1. { drawn.height } else { layout::needed_height(&element, render::measure) });
            (element.x, element.y) = (center.x - element.width / 2., center.y - element.height / 2.);
            if !self.crowded(&element) {
                break;
            }
        }
        if let Some(mut inner) = inner {
            if element.groups.is_empty() {
                element.groups = drawn.groups;
            }
            let from_center = inner.center() - vec2(drawn.width / 2., drawn.height / 2.);
            (inner.x, inner.y) = (center.x + from_center.x - inner.width / 2., center.y + from_center.y - inner.height / 2.);
            inner.groups.clone_from(&element.groups);
            inner.id = self.unused(inner.id);
            let above = self.editor.elements.iter().position(|other| other.id == id).map_or(self.editor.elements.len(), |index| index + 1);
            self.editor.elements.insert(above, inner);
        }
        self.put(element);
        self.editor.remeasure(id);
        Ok(())
    }

    /// 是不是快挨上旁边的形状了；包着它的、在它里面的不算
    fn crowded(&self, element: &Element) -> bool {
        let area = element.aabb();
        let solid = |other: &&Element| other.id != element.id && (other.kind.can_bind()) && !other.groups.iter().any(|group| element.groups.contains(group));
        self.editor.elements.iter().filter(solid).map(Element::aabb).any(|other| {
            other.intersects(area.expanded(FRAME_MARGIN)) && !other.contains_rect(area.expanded(-1.)) && !area.contains_rect(other)
        })
    }

    /// 改大小，左上角不动
    fn resize(&mut self, id: &str, size: Vec2, what: &str) -> Outcome<()> {
        let Some(mut element) = self.editor.element(id).cloned() else { return Ok(()) };
        if !(element.kind.is_container() || element.kind == Kind::Frame) {
            return Err(format!("{what}: only shapes and groups can be resized"));
        }
        if size.x < 8. || size.y < 8. {
            return Err(format!("{what}: `size` must be at least 8 × 8"));
        }
        let by = vec2(size.x - element.width, size.y - element.height) * 0.5;
        if let Some(mut inner) = formula::inside(&element, &self.editor.elements).cloned() {
            inner.translate(by);
            self.put(inner);
        }
        (element.width, element.height) = (size.x, size.y);
        self.put(element);
        // 字装不下时还会撑高
        self.editor.remeasure(id);
        Ok(())
    }

    fn set_line(&mut self, mut line: Element, fields: &Fields, label: Option<String>) -> Outcome<()> {
        if let Some(label) = label {
            if line.text.is_empty() {
                // 没写字的线，文件里不记字号
                (line.style.font, line.style.font_size) = self.line_font();
            }
            line.text = tex::readable(&label);
        }
        if fields.get("dashed").is_some() {
            line.style.stroke_style = if fields.flag("dashed")? { StrokeStyle::Dashed } else { StrokeStyle::Solid };
        }
        if let Some(text) = fields.string("stroke")? {
            line.style.stroke = Color::parse(text).ok_or_else(|| format!("{}: `stroke` must be a color like #3b6ea8", fields.what))?;
        }
        if let Some(kind) = fields.pick("kind", &spec::EDGE_KINDS)? {
            (line.start_head, line.end_head) = spec::heads(kind, self.usual_head());
        }
        let route = fields.pick("route", &["elbow", "straight", "curve"])?;
        let ends = [fields.string("from")?, fields.string("to")?];
        if route.is_some() || ends.iter().any(Option::is_some) {
            if let Some(route) = route {
                line.style.arrow = arrow_of(route);
                line.style.round = line.style.arrow != ArrowKind::Straight;
            }
            self.attach(&mut line, ends, &fields.what)?;
        }
        self.put(line);
        Ok(())
    }

    /// 改接到别的形状上，重新走一遍。没写的那一头照旧
    fn attach(&self, line: &mut Element, ends: [Option<&str>; 2], what: &str) -> Outcome<()> {
        let now = [&line.start_bind, &line.end_bind].map(|bind| bind.as_ref().map(|bind| bind.id.clone()));
        let mut shapes = [None, None];
        for (index, shape) in shapes.iter_mut().enumerate() {
            if let Some(id) = ends[index].or(now[index].as_deref()) {
                *shape = Some(self.joint(id, what)?);
            }
        }
        line.bake_rotation();
        let points = line.absolute_points();
        let (Some(first), Some(last)) = (points.first().copied(), points.last().copied()) else { return Ok(()) };
        let (start, end) = match shapes {
            [Some(from), Some(to)] if from.id == to.id => return Err(format!("{what}: a connection must connect two different elements")),
            [Some(from), Some(to)] => spec::contacts(from, to, line.style.arrow, (None, None), 0.),
            [Some(from), None] => (from.nearest_on_outline(last), last),
            [None, Some(to)] => (first, to.nearest_on_outline(first)),
            [None, None] => (first, last),
        };
        line.fixed.clear();
        line.set_absolute_points(&[start, end]);
        line.start_bind = shapes[0].map(|shape| Bind { id: shape.id.clone(), ratio: shape.ratio_of(start) });
        line.end_bind = shapes[1].map(|shape| Bind { id: shape.id.clone(), ratio: shape.ratio_of(end) });
        Ok(())
    }

    /// 连线能接的元素。形状里的公式接到形状上
    fn joint(&self, id: &str, what: &str) -> Outcome<&Element> {
        let element = self.find(id, what)?;
        let element = formula::host(element, &self.editor.elements).filter(|_| formula::source(element).is_some()).unwrap_or(element);
        if !element.kind.can_bind() {
            return Err(format!("{what}: `{id}` is a {}; connections attach to shapes, texts and formulas", super::describe::kind_name(element.kind)));
        }
        Ok(element)
    }

    /// 图上的箭头平常是什么样
    fn usual_head(&self) -> Head {
        let heads = self.editor.elements.iter().flat_map(|element| [element.end_head, element.start_head]).flatten();
        heads.into_iter().find(|head| matches!(head, Head::Arrow | Head::Triangle)).unwrap_or(Head::Triangle)
    }

    fn shift(&mut self, value: &Value, what: String) -> Outcome<()> {
        let fields = Fields::of(value, what, &["op", "id", "by", "next_to", "side"])?;
        let element = self.target(&fields)?;
        if element.kind.is_linear() && (element.start_bind.is_some() || element.end_bind.is_some()) {
            return Err(format!("{}: a connection follows what it connects; change its `from` or `to` with `set`", fields.what));
        }
        let partners = self.partners(&element);
        let by = match (pair(&fields, "by")?, fields.string("next_to")?) {
            (Some(by), None) => by,
            (None, Some(next)) => {
                let mut own = partners.clone();
                own.push(element.id.clone());
                let anchor = self.find(next, &fields.what)?;
                if own.contains(&anchor.id) {
                    return Err(format!("{}: `next_to` must be another element", fields.what));
                }
                let side = fields.pick("side", &spec::SIDES)?.unwrap_or("right");
                self.beside(anchor, vec2(element.aabb().w, element.aabb().h), side, &own) - element.center()
            }
            _ => return Err(format!("{}: give either `by` ([dx, dy]) or `next_to` with `side`", fields.what)),
        };
        let mut moving: Vec<String> = partners;
        moving.push(element.id.clone());
        if element.kind == Kind::Frame {
            moving.extend(self.editor.elements.iter().filter(|other| other.frame.as_ref() == Some(&element.id)).map(|other| other.id.clone()));
            // 套在里面的画框和它的东西也一起走
            let area = element.bounds();
            let nested: Vec<String> = self.editor.elements.iter().filter(|other| other.kind == Kind::Frame && other.id != element.id && area.contains_rect(other.bounds())).map(|other| other.id.clone()).collect();
            moving.extend(self.editor.elements.iter().filter(|other| other.frame.as_ref().is_some_and(|frame| nested.contains(frame))).map(|other| other.id.clone()));
            moving.extend(nested);
        }
        let moving: HashSet<String> = moving.into_iter().collect();
        for other in self.editor.elements.iter_mut().filter(|other| moving.contains(&other.id)) {
            // 接着别处的线由编辑器重新接好，不用跟着平移
            if !(other.kind.is_linear() && (other.start_bind.is_some() || other.end_bind.is_some())) || element.kind == Kind::Frame {
                other.translate(by);
            }
        }
        self.touched.push((element.id.clone(), element.center()));
        Ok(())
    }

    fn add(&mut self, value: &Value, what: &str) -> Outcome<()> {
        let mut node = value.as_object().cloned().unwrap_or_default();
        node.remove("op");
        let place: Map<String, Value> = ["next_to", "side"].into_iter().filter_map(|key| node.remove(key).map(|value| (key.to_string(), value))).collect();
        let place = Value::Object(place);
        let place = Fields::of(&place, what.to_string(), &["next_to", "side"])?;
        if node.contains_key("at") {
            return Err(format!("{what}: place it with `next_to` and `side`, not `at`"));
        }
        let anchor = place.string("next_to")?.map(|id| self.find(id, what)).transpose()?.cloned();
        if !node.contains_key("id") {
            let id = (1..).map(|number| format!("node-{number}")).find(|id| !self.has_id(id)).unwrap_or_default();
            node.insert("id".into(), json!(id));
        }
        node.insert("at".into(), json!([0, 0]));
        let mut pen = Pen::new(self.palette, self.shape_style(anchor.as_ref()), self.usual_head(), self.ids());
        let node = pen.node(&Value::Object(node), 0).map_err(|error| format!("{what}: {error}"))?;
        let side = place.pick("side", &spec::SIDES)?.unwrap_or("right");
        let center = match &anchor {
            Some(anchor) => self.beside(anchor, node.size(), side, &[]),
            None => {
                let refs = render::extent(self.editor.elements.iter().filter(|element| element.kind != Kind::Comment)).unwrap_or_default();
                vec2(refs.right() + GAP.x + node.size().x / 2., refs.center().y)
            }
        };
        let corner = center - node.size() * 0.5;
        let from = anchor.as_ref().map_or(center, Element::center);
        for mut part in node.parts {
            part.translate(corner);
            self.done.added.push(part.id.clone());
            self.editor.elements.push(part);
        }
        // 公式跟着形状，不单独报
        if self.done.added.len() > 1 && self.done.added.last().is_some_and(|id| id.ends_with("-formula")) {
            self.done.added.pop();
        }
        if let Some(id) = self.done.added.last() {
            self.touched.push((id.clone(), from));
        }
        Ok(())
    }

    fn connect(&mut self, value: &Value, what: &str) -> Outcome<()> {
        let mut map = value.as_object().cloned().unwrap_or_default();
        map.remove("op");
        // 没写走法就和图上别的连线一样
        let like = self.editor.elements.iter().find(|element| element.kind == Kind::Arrow).map(|line| line.style);
        if let Some(style) = like
            && !map.contains_key("route")
        {
            map.insert("route".into(), json!(route_name(style.arrow)));
        }
        let value = Value::Object(map);
        let edge = Edge::read(&value, 0).map_err(|error| format!("{what}: {error}"))?;
        let (from, to) = (self.joint(edge.from, what)?.clone(), self.joint(edge.to, what)?.clone());
        let between = |line: &&Element| {
            let ends = [&line.start_bind, &line.end_bind].map(|bind| bind.as_ref().map(|bind| bind.id.as_str()));
            ends == [Some(from.id.as_str()), Some(to.id.as_str())] || ends == [Some(to.id.as_str()), Some(from.id.as_str())]
        };
        // 已经有线时往旁边错开：一边一条，轮流来
        let count = self.editor.elements.iter().filter(|element| element.kind.is_linear()).filter(between).count();
        let shift = if count == 0 { 0. } else { spec::PARALLEL * count.div_ceil(2) as f32 * if count % 2 == 1 { 1. } else { -1. } };
        let (font, size) = self.line_font();
        let style = Style { stroke_style: StrokeStyle::Solid, font, font_size: size / spec::LABEL_RATIO, ..like.unwrap_or_else(|| self.look().style()) };
        let used = self.ids();
        let index = (0..=count).find(|index| !used.contains(&spec::edge_id(&edge, *index))).unwrap_or_default();
        let mut pen = Pen::new(self.palette, style, self.usual_head(), used);
        let line = pen.edge(&edge, index, (&from, &to), shift.clamp(-0.45, 0.45)).map_err(|error| format!("{what}: {error}"))?;
        self.done.added.push(line.id.clone());
        self.editor.elements.push(line);
        Ok(())
    }

    /// 连着它的线一起删：留下来的箭头会指着空地方
    fn delete(&mut self, value: &Value, what: String) -> Outcome<()> {
        let fields = Fields::of(value, what, &["op", "id"])?;
        let element = self.target(&fields)?;
        let mut doomed = self.partners(&element);
        doomed.push(element.id);
        let hangs = |bind: &Option<Bind>| bind.as_ref().is_some_and(|bind| doomed.contains(&bind.id));
        let lines: Vec<String> = self
            .editor
            .elements
            .iter()
            .filter(|line| line.kind.is_linear() && !line.locked && (hangs(&line.start_bind) || hangs(&line.end_bind)))
            .map(|line| line.id.clone())
            .collect();
        doomed.extend(lines);
        self.editor.elements.retain(|other| !doomed.contains(&other.id));
        self.done.added.retain(|id| !doomed.contains(id));
        self.done.removed.extend(doomed);
        Ok(())
    }

    // ---- 样式 ----

    fn ids(&self) -> HashSet<String> {
        self.editor.elements.iter().map(|element| element.id.clone()).collect()
    }

    fn look(&self) -> Look {
        if Look::Hand.is_on(&self.editor.elements) { Look::Hand } else { Look::Paper }
    }

    /// 连线上的字用什么字体、多大：照别的连线，都没写字时比节点里的小一点
    fn line_font(&self) -> (Font, f32) {
        let written = self.editor.elements.iter().find(|element| element.kind.is_linear() && !element.text.is_empty());
        written.map_or_else(
            || {
                let style = self.shape_style(None);
                (style.font, style.font_size * spec::LABEL_RATIO)
            },
            |line| (line.style.font, line.style.font_size),
        )
    }

    /// 新节点的线宽、字体、字号照旁边的来，颜色不照抄
    fn shape_style(&self, anchor: Option<&Element>) -> Style {
        let usual = self.look().style();
        let texts = |element: &&Element| element.kind.is_container() && !element.text.is_empty() && element.style.vertical_align.is_none();
        let like = anchor.filter(|anchor| anchor.kind.is_container() || anchor.kind == Kind::Text).or_else(|| self.editor.elements.iter().find(texts));
        like.map_or(usual, |like| Style {
            font: like.style.font,
            font_size: like.style.font_size,
            roughness: like.style.roughness,
            stroke_width: if like.kind.is_container() { like.style.stroke_width } else { usual.stroke_width },
            ..usual
        })
    }

    /// 换成另一套配色：颜色正好是某套配色里的才换，用户自己挑的颜色不动
    fn repaint(&mut self, palette: Palette) -> Outcome<()> {
        let pairs = |palette: Palette| {
            let roles = palette.roles().map(|(_, fill, stroke)| (fill, stroke));
            let regions = spec::REGION_KINDS.map(|kind| palette.region(kind));
            roles.into_iter().chain(regions).filter_map(|(fill, stroke)| Some((Color::parse(fill)?, Color::parse(stroke)?))).collect::<Vec<_>>()
        };
        let wanted = pairs(palette);
        let known: Vec<_> = Palette::ALL.iter().flat_map(|old| pairs(*old).into_iter().zip(wanted.iter().copied())).collect();
        let mut found = false;
        for element in self.editor.elements.iter_mut().filter(|element| element.kind.is_shape()) {
            let now = (element.style.background, element.style.stroke);
            if let Some((_, (fill, stroke))) = known.iter().find(|((fill, stroke), _)| now == (Some(*fill), *stroke)) {
                found = true;
                if !element.locked {
                    // 字的颜色不跟着边框变
                    let ink = element.text_color.unwrap_or(element.style.stroke);
                    (element.style.background, element.style.stroke) = (Some(*fill), *stroke);
                    element.text_color = Some(ink).filter(|ink| ink != stroke && !element.text.is_empty());
                }
            }
        }
        if found { Ok(()) } else { Err("palette: no shape uses Plume's role colors; set `role` or `fill` of each element instead".into()) }
    }

    // ---- 位置 ----

    /// 在 `anchor` 的哪一边放一块 `size` 大小的东西，返回中心。正对着的地方占了就往两旁挪，再不行往远处挪。
    fn beside(&self, anchor: &Element, size: Vec2, side: &str, own: &[String]) -> Vec2 {
        let area = anchor.aabb();
        let taken: Vec<Rect> = self
            .editor
            .elements
            .iter()
            .filter(|other| other.id != anchor.id && !own.contains(&other.id))
            .filter(|other| !matches!(other.kind, Kind::Comment | Kind::Frame) && !other.kind.is_linear())
            .map(Element::aabb)
            // 垫在下面的区域不算占着
            .filter(|other| !other.contains_rect(area))
            .collect();
        let (toward, across) = match side {
            "left" => (vec2(-1., 0.), vec2(0., 1.)),
            "top" => (vec2(0., -1.), vec2(1., 0.)),
            "bottom" => (vec2(0., 1.), vec2(1., 0.)),
            _ => (vec2(1., 0.), vec2(0., 1.)),
        };
        let first = vec2((area.w + size.x) / 2. + GAP.x, (area.h + size.y) / 2. + GAP.y);
        let step = size + GAP * 0.6;
        let spot = |far: i32, aside: i32| {
            let out = vec2(toward.x * first.x, toward.y * first.y) + vec2(toward.x * step.x, toward.y * step.y) * far as f32;
            area.center() + out + vec2(across.x * step.x, across.y * step.y) * aside as f32
        };
        let fits = |center: Vec2| {
            let room = Rect { x: center.x - size.x / 2., y: center.y - size.y / 2., w: size.x, h: size.y }.expanded(8.);
            !taken.iter().any(|other| other.intersects(room))
        };
        let spots = (0..40).flat_map(|far| [0, 1, -1, 2, -2].map(|aside| spot(far, aside)));
        spots.into_iter().find(|center| fits(*center)).unwrap_or_else(|| spot(0, 0))
    }

    /// 挪动、撑大、新加的元素露在原来的画框外面一截时，把画框撑大。定了印刷宽度的画框就是整张图，
    /// 完全在外面也包进来；别的画框，整个挪出去就是不归它了。
    fn stretch_frames(&mut self) {
        let mut frames: Vec<usize> = (0..self.editor.elements.len()).filter(|index| self.editor.elements[*index].kind == Kind::Frame).collect();
        // 里面的先撑大，外面的再跟着
        frames.sort_by(|a, b| {
            let size = |index: usize| self.editor.elements[index].width * self.editor.elements[index].height;
            size(*a).total_cmp(&size(*b))
        });
        let mut boxes: Vec<(String, Rect, Vec2)> =
            self.touched.iter().filter_map(|(id, center)| Some((id.clone(), self.editor.element(id)?.aabb(), *center))).collect();
        for index in frames {
            let frame = &self.editor.elements[index];
            if frame.locked {
                continue;
            }
            let (id, before, page) = (frame.id.clone(), frame.bounds(), paper::width(frame).is_some());
            let mut area = before;
            for (_, touched, center) in boxes.iter().filter(|(touched, ..)| *touched != id) {
                let stays = before.contains(*center) && (page || before.intersects(*touched));
                if stays && !before.contains_rect(touched.expanded(-1.)) {
                    area = area.union(touched.expanded(FRAME_MARGIN));
                }
            }
            if area != before {
                let frame = &mut self.editor.elements[index];
                (frame.x, frame.y, frame.width, frame.height) = (area.x, area.y, area.w, area.h);
                boxes.push((id, area, before.center()));
            }
        }
    }
}

/// 一对数：[横, 竖]
fn pair(fields: &Fields, key: &str) -> Outcome<Option<Vec2>> {
    let Some(value) = fields.get(key) else { return Ok(None) };
    let numbers: Option<Vec<f64>> = value.as_array().and_then(|pair| pair.iter().map(Value::as_f64).collect());
    match numbers.as_deref() {
        Some([x, y]) if x.abs() <= f64::from(MAX_SPAN) && y.abs() <= f64::from(MAX_SPAN) => Ok(Some(vec2(*x as f32, *y as f32))),
        _ => Err(format!("{}: `{key}` must be two numbers, each at most {MAX_SPAN}", fields.what)),
    }
}

fn arrow_of(route: &str) -> ArrowKind {
    match route {
        "straight" => ArrowKind::Straight,
        "curve" => ArrowKind::Curve,
        _ => ArrowKind::Elbow,
    }
}

fn route_name(arrow: ArrowKind) -> &'static str {
    match arrow {
        ArrowKind::Straight => "straight",
        ArrowKind::Curve => "curve",
        ArrowKind::Elbow => "elbow",
    }
}
