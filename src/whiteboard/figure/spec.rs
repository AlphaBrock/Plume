//! 科研图描述：通路图、机制图、分面板的图，Mermaid 排不出来的用它。AI 写面板、区域、节点和连接关系，
//! 位置写在网格上（第几列、第几行），格子多大、形状多大、线怎么走由这里定。写错的名字都指出是哪一个。
//!
//! 节点放在格子正中；区域从格子 `from` 的左上角铺到格子 `to` 的左上角（不含 `to` 那一格）。

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use super::look::{Look, Palette};
use super::paper;
use crate::whiteboard::core::model::{
    Align, ArrowKind, Bind, Color, Element, FillStyle, Form, Head, Kind, Rect, StrokeStyle, Style, Vec2, vec2,
};
use crate::whiteboard::core::{layout, route, tex};
use crate::whiteboard::mermaid;
use crate::whiteboard::render::{self, formula};

/// 一格至少多大、最多撑到多大；形状之间至少留多宽
const CELL: (f32, f32) = (150., 84.);
const MAX_CELL: (f32, f32) = (480., 260.);
const GAP: (f32, f32) = (56., 34.);
/// 错开不到这么多格的当作同一列、同一行
const SAME: f32 = 0.3;
/// 连线上的字比节点里的小一点，两边至少留多长的线
pub(super) const LABEL_RATIO: f32 = 0.85;
const LABEL_LINE: f32 = 56.;
/// 同样两个节点之间有几条线时，接点往边的两头错开多少
pub(super) const PARALLEL: f32 = 0.22;
/// 面板的字母、标题多大，离内容多远，面板之间多远
const LETTER_SIZE: f32 = 22.;
const TITLE_SIZE: f32 = 16.;
const TITLE_GAP: f32 = 14.;
const PANEL_GAP: (f32, f32) = (64., 48.);
/// 整张图外面的画框留多宽的边；图小时字印出来不超过这么多磅
const PAGE_MARGIN: f32 = 10.;
const PAGE_POINTS: f32 = 8.;
/// 一张图最多多少个元素、网格最大到第几格
const MAX_ITEMS: usize = 400;
const MAX_GRID: f32 = 60.;

pub(super) const NODE_SHAPES: [&str; 11] =
    ["box", "round", "ellipse", "circle", "diamond", "cylinder", "hexagon", "slanted", "double", "text", "formula"];
pub(super) const REGION_KINDS: [&str; 5] = ["area", "cell", "nucleus", "organelle", "membrane"];
pub(super) const EDGE_KINDS: [&str; 4] = ["activate", "inhibit", "line", "both"];
const ROUTES: [&str; 3] = ["elbow", "straight", "curve"];
pub(super) const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];
const ROLES: [&str; 4] = ["input", "process", "emphasis", "output"];

pub(super) type Outcome<T> = Result<T, String>;

/// 一个 JSON 对象和它在报错里的称呼
pub(super) struct Fields<'a> {
    pub what: String,
    map: &'a Map<String, Value>,
}

impl<'a> Fields<'a> {
    pub fn of(value: &'a Value, what: String, known: &[&str]) -> Outcome<Self> {
        let map = value.as_object().ok_or_else(|| format!("{what} must be an object"))?;
        if let Some(key) = map.keys().find(|key| !known.contains(&key.as_str())) {
            if ["data", "axes", "axis", "values", "points", "series", "chart"].contains(&key.as_str()) {
                return Err(format!("{what}: `{key}` is not supported. This tool draws schematic figures, not data plots."));
            }
            return Err(format!("{what}: unknown field `{key}`. Known fields: {}", known.join(", ")));
        }
        Ok(Self { what, map })
    }

    pub fn get(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key).filter(|value| !value.is_null())
    }

    pub fn string(&self, key: &str) -> Outcome<Option<&'a str>> {
        self.get(key).map(|value| value.as_str().ok_or_else(|| format!("{}: `{key}` must be a string", self.what))).transpose()
    }

    pub fn flag(&self, key: &str) -> Outcome<bool> {
        self.get(key).map_or(Ok(false), |value| value.as_bool().ok_or_else(|| format!("{}: `{key}` must be true or false", self.what)))
    }

    pub fn pick(&self, key: &str, allowed: &[&'static str]) -> Outcome<Option<&'static str>> {
        let Some(name) = self.string(key)? else { return Ok(None) };
        let found = allowed.iter().copied().find(|other| *other == name);
        found.map(Some).ok_or_else(|| format!("{}: unknown {key} `{name}`. Use one of {}", self.what, allowed.join(", ")))
    }

    /// 网格上的 [列, 行]
    fn cell(&self, key: &str) -> Outcome<Option<Vec2>> {
        let Some(value) = self.get(key) else { return Ok(None) };
        let numbers: Option<Vec<f64>> = value.as_array().and_then(|pair| pair.iter().map(Value::as_f64).collect());
        match numbers.as_deref() {
            Some([x, y]) if x.abs() <= f64::from(MAX_GRID) && y.abs() <= f64::from(MAX_GRID) => Ok(Some(vec2(*x as f32, *y as f32))),
            _ => Err(format!("{}: `{key}` must be [column, row], each at most {MAX_GRID}", self.what)),
        }
    }

    fn need_cell(&self, key: &str) -> Outcome<Vec2> {
        self.cell(key)?.ok_or_else(|| format!("{}: `{key}` ([column, row]) is required", self.what))
    }

    fn color(&self, key: &str) -> Outcome<Option<Color>> {
        let Some(text) = self.string(key)? else { return Ok(None) };
        Color::parse(text).map(Some).ok_or_else(|| format!("{}: `{key}` must be a color like #e3eefb", self.what))
    }

    fn list(&self, key: &str) -> Outcome<&'a [Value]> {
        match self.get(key) {
            None => Ok(&[]),
            Some(value) => value.as_array().map(Vec::as_slice).ok_or_else(|| format!("{}: `{key}` must be a list", self.what)),
        }
    }
}

/// 一项在报错里怎么称呼：有 id 的用 id，没有的用第几个
fn called(kind: &str, value: &Value, index: usize) -> String {
    match value.get("id").and_then(Value::as_str) {
        Some(id) => format!("{kind} `{id}`"),
        None => format!("{kind} {}", index + 1),
    }
}

pub(super) struct Node {
    at: Vec2,
    /// 第一个是连线连的那个；左上角在原点
    pub parts: Vec<Element>,
}

impl Node {
    pub fn size(&self) -> Vec2 {
        vec2(self.parts[0].width, self.parts[0].height)
    }
}

pub(super) struct Edge<'a> {
    fields: Fields<'a>,
    id: Option<&'a str>,
    pub from: &'a str,
    pub to: &'a str,
    label: String,
}

impl<'a> Edge<'a> {
    pub fn read(value: &'a Value, index: usize) -> Outcome<Self> {
        let what = match (value.get("from").and_then(Value::as_str), value.get("to").and_then(Value::as_str)) {
            (Some(from), Some(to)) => format!("Edge `{from}` → `{to}`"),
            _ => called("Edge", value, index),
        };
        let known = ["id", "from", "to", "kind", "label", "dashed", "route", "from_side", "to_side", "stroke"];
        let fields = Fields::of(value, what.clone(), &known)?;
        let end = |key: &str| fields.string(key)?.ok_or_else(|| format!("{what}: `{key}` is required"));
        let (from, to) = (end("from")?, end("to")?);
        if from == to {
            return Err(format!("{what}: an edge must connect two different nodes"));
        }
        Ok(Self { id: fields.string("id")?, from, to, label: plain(fields.string("label")?.unwrap_or_default()), fields })
    }
}

/// 连线的 id：没写时用两头的 id，同样两头的第几条接在后面
pub(super) fn edge_id(edge: &Edge, index: usize) -> String {
    let nth = if index == 0 { String::new() } else { format!("-{}", index + 1) };
    edge.id.map_or_else(|| format!("{}->{}{nth}", edge.from, edge.to), str::to_string)
}

/// 不排公式的地方写的字：换行和简单的公式写成普通字符
pub(super) fn plain(text: &str) -> String {
    tex::readable(&breaks(text))
}

pub(super) fn breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace("<br/>", "\n").replace("<br>", "\n")
}

/// 这种连线两头的样子
pub(super) fn heads(kind: &str, usual: Head) -> (Option<Head>, Option<Head>) {
    match kind {
        "inhibit" => (None, Some(Head::Bar)),
        "line" => (None, None),
        "both" => (Some(usual), Some(usual)),
        _ => (None, Some(usual)),
    }
}

/// 节点的形状名对应画布上的哪种
pub(super) fn shape_of(name: &str) -> (Kind, Option<Form>) {
    match name {
        "ellipse" | "circle" => (Kind::Ellipse, None),
        "diamond" => (Kind::Diamond, None),
        "cylinder" => (Kind::Rectangle, Some(Form::Cylinder)),
        "hexagon" => (Kind::Rectangle, Some(Form::Hexagon)),
        "slanted" => (Kind::Rectangle, Some(Form::Slanted)),
        "double" => (Kind::Rectangle, Some(Form::Walled)),
        _ => (Kind::Rectangle, None),
    }
}

/// 画的时候一直要用的东西
pub(super) struct Pen {
    palette: Palette,
    style: Style,
    /// 平常的箭头
    head: Head,
    seed: u32,
    /// 用过的 id
    used: HashSet<String>,
    /// 还能再画多少个
    left: usize,
}

impl Pen {
    pub fn new(palette: Palette, style: Style, head: Head, used: HashSet<String>) -> Self {
        Self { palette, style: Style { background: None, ..style }, head, seed: used.len() as u32, used, left: MAX_ITEMS }
    }

    fn element(&mut self, kind: Kind, id: &str, what: &str) -> Outcome<Element> {
        if id.trim().is_empty() || id.len() > 64 {
            return Err(format!("{what}: `id` must have 1 to 64 characters"));
        }
        if !self.used.insert(id.to_string()) {
            return Err(format!("{what}: the id `{id}` is used twice"));
        }
        self.left = self.left.checked_sub(1).ok_or_else(|| format!("the figure has more than {MAX_ITEMS} items; split it"))?;
        self.seed += 1;
        Ok(Element::new(kind, id.to_string(), self.seed, self.style, Vec2::default()))
    }

    fn text(&mut self, id: &str, what: &str, text: &str, size: f32) -> Outcome<Element> {
        let mut element = self.element(Kind::Text, id, what)?;
        element.text = text.to_string();
        element.style.font_size = size;
        (element.width, element.height) = text_size(text, &element.style);
        Ok(element)
    }

    pub fn paint(&self, element: &mut Element, fields: &Fields, fallback: Option<(&str, &str)>) -> Outcome<()> {
        let role = fields.pick("role", &ROLES)?;
        let named = role.and_then(|role| self.palette.roles().into_iter().find(|(name, ..)| *name == role)).map(|(_, fill, stroke)| (fill, stroke));
        if let Some((fill, stroke)) = named.or(fallback) {
            element.style.background = Color::parse(fill);
            element.style.stroke = Color::parse(stroke).unwrap_or(element.style.stroke);
            element.text_color = Some(Color::BLACK);
        }
        if let Some(fill) = fields.color("fill")? {
            element.style.background = Some(fill);
        }
        if let Some(stroke) = fields.color("stroke")? {
            element.style.stroke = stroke;
            element.text_color = Some(Color::BLACK);
        }
        element.style.fill = FillStyle::Solid;
        element.text_color = element.text_color.filter(|color| *color != element.style.stroke);
        Ok(())
    }

    pub fn node(&mut self, value: &Value, index: usize) -> Outcome<Node> {
        let what = called("Node", value, index);
        let fields = Fields::of(value, what.clone(), &["id", "label", "tex", "at", "shape", "role", "fill", "stroke"])?;
        let id = fields.string("id")?.ok_or_else(|| format!("{what}: `id` is required"))?;
        let at = fields.need_cell("at")?;
        let (label, tex) = (fields.string("label")?, fields.string("tex")?);
        if label.is_some() && tex.is_some() {
            return Err(format!("{what}: use either `label` or `tex`, not both"));
        }
        let shape = fields.pick("shape", &NODE_SHAPES)?.unwrap_or(if tex.is_some() { "formula" } else { "box" });
        let label = breaks(label.unwrap_or_default());
        let bad = |error: String| format!("{what}: the formula could not be typeset: {error}");
        if shape == "formula" {
            let source = tex.map(str::to_string).or_else(|| tex::whole(&label)).ok_or_else(|| format!("{what}: a formula needs `tex`"))?;
            let plain = self.element(Kind::Image, id, &what)?;
            let style = Style { stroke: fields.color("stroke")?.unwrap_or(self.style.stroke), ..self.style };
            return Ok(Node { at, parts: vec![formula::element(plain.id, plain.seed, &source, style).map_err(bad)?] });
        }
        if let Some(tex) = tex {
            // 先排一遍，写错了说清楚；直接放进形状里会显示成源码
            formula::element("check".into(), 1, tex, self.style).map_err(bad)?;
        }
        let label = tex.map_or(label, |tex| format!("${}$", tex::bare(tex)));
        if shape == "text" {
            let mut element = self.text(id, &what, &tex::readable(&label), self.style.font_size)?;
            self.paint(&mut element, &fields, None)?;
            element.style.background = None;
            return Ok(Node { at, parts: vec![element] });
        }
        let (kind, form) = shape_of(shape);
        let mut element = self.element(kind, id, &what)?;
        element.style.round = shape == "round";
        element.set_form(form);
        self.paint(&mut element, &fields, None)?;
        if element.style.background.is_none() {
            // 放在有颜色的区域上也看得清
            element.style.background = Some(Color::WHITE);
        }
        let parts = mermaid::label_shape(element, shape == "circle", &label, self.style, render::measure);
        Ok(Node { at, parts })
    }

    /// 区域的底板，和要另外写的名称
    fn region(&mut self, value: &Value, index: usize, unit: Vec2) -> Outcome<Vec<Element>> {
        let what = called("Region", value, index);
        let fields = Fields::of(value, what.clone(), &["id", "label", "kind", "from", "to", "role", "fill", "stroke", "dashed"])?;
        let id = fields.string("id")?.ok_or_else(|| format!("{what}: `id` is required"))?;
        let (from, to) = (fields.need_cell("from")?, fields.need_cell("to")?);
        if to.x <= from.x || to.y <= from.y {
            return Err(format!("{what}: `to` must be to the right of and below `from`"));
        }
        let name = fields.pick("kind", &REGION_KINDS)?.unwrap_or("area");
        let kind = if matches!(name, "nucleus" | "organelle") { Kind::Ellipse } else { Kind::Rectangle };
        let mut element = self.element(kind, id, &what)?;
        (element.x, element.y) = (from.x * unit.x, from.y * unit.y);
        (element.width, element.height) = ((to.x - from.x) * unit.x, (to.y - from.y) * unit.y);
        element.style.round = true;
        element.set_form(match name {
            "area" => None,
            "membrane" => Some(Form::Membrane),
            _ => Some(Form::Walled),
        });
        self.paint(&mut element, &fields, Some(self.palette.region(name)))?;
        if fields.flag("dashed")? {
            element.style.stroke_style = StrokeStyle::Dashed;
        }
        let label = plain(fields.string("label")?.unwrap_or_default());
        if label.trim().is_empty() {
            return Ok(vec![element]);
        }
        if name == "membrane" {
            // 膜里写不下字：写在右端的上面
            let ink = element.style.stroke;
            let mut text = self.text(&format!("{id}-label"), &what, &label, self.style.font_size * LABEL_RATIO)?;
            text.style.stroke = ink;
            (text.x, text.y) = (element.x + element.width - text.width, element.y - text.height - 4.);
            element.groups = vec![format!("{id}-group")];
            text.groups = element.groups.clone();
            return Ok(vec![element, text]);
        }
        element.text = label;
        element.style.vertical_align = Some(Align::Start);
        if kind == Kind::Rectangle {
            element.style.align = Some(Align::Start);
        }
        Ok(vec![element])
    }

    pub fn edge(&mut self, edge: &Edge, index: usize, ends: (&Element, &Element), shift: f32) -> Outcome<Element> {
        let what = &edge.fields.what;
        let id = edge_id(edge, index);
        let mut line = self.element(Kind::Arrow, &id, what)?;
        let kind = edge.fields.pick("kind", &EDGE_KINDS)?.unwrap_or("activate");
        let route = edge.fields.pick("route", &ROUTES)?.unwrap_or("elbow");
        (line.start_head, line.end_head) = heads(kind, self.head);
        line.style.arrow = match route {
            "straight" => ArrowKind::Straight,
            "curve" => ArrowKind::Curve,
            _ => ArrowKind::Elbow,
        };
        line.style.round = route != "straight";
        line.style.background = None;
        if edge.fields.flag("dashed")? {
            line.style.stroke_style = StrokeStyle::Dashed;
        }
        line.style.stroke = match edge.fields.color("stroke")? {
            Some(stroke) => stroke,
            None => line.style.stroke,
        };
        line.style.font_size *= LABEL_RATIO;
        line.text = edge.label.clone();
        let (from, to) = ends;
        let sides = (edge.fields.pick("from_side", &SIDES)?, edge.fields.pick("to_side", &SIDES)?);
        let (start, end) = contacts(from, to, line.style.arrow, sides, shift);
        line.start_bind = Some(Bind { id: from.id.clone(), ratio: from.ratio_of(start) });
        line.end_bind = Some(Bind { id: to.id.clone(), ratio: to.ratio_of(end) });
        line.set_absolute_points(&[start, end]);
        Ok(line)
    }

    /// 一个面板，左上角在原点。返回元素和占的大小
    fn panel(&mut self, fields: &Fields, lettered: bool) -> Outcome<(Vec<Element>, Vec2)> {
        let nodes: Vec<Node> =
            fields.list("nodes")?.iter().enumerate().map(|(index, value)| self.node(value, index)).collect::<Outcome<_>>()?;
        let mut edges = Vec::new();
        for (index, value) in fields.list("edges")?.iter().enumerate() {
            edges.push(Edge::read(value, index)?);
        }
        let unit = cell_size(&nodes, &edges, &self.style);

        let mut elements = Vec::new();
        for (index, value) in fields.list("regions")?.iter().enumerate() {
            elements.extend(self.region(value, index, unit)?);
        }
        for node in nodes {
            let corner = vec2((node.at.x + 0.5) * unit.x, (node.at.y + 0.5) * unit.y) - node.size() * 0.5;
            elements.extend(node.parts.into_iter().map(|mut part| {
                (part.x, part.y) = (part.x + corner.x, part.y + corner.y);
                part
            }));
        }
        if elements.is_empty() {
            return Err(format!("{} has no nodes or regions", fields.what));
        }
        let shapes: HashMap<String, Element> = elements.iter().map(|element| (element.id.clone(), element.clone())).collect();
        let mut seen: HashMap<(&str, &str), usize> = HashMap::new();
        let pair = |edge: &Edge<'_>| if edge.from < edge.to { (edge.from.to_string(), edge.to.to_string()) } else { (edge.to.to_string(), edge.from.to_string()) };
        let mut pairs: HashMap<(String, String), (usize, usize)> = HashMap::new();
        for edge in &edges {
            pairs.entry(pair(edge)).or_default().1 += 1;
        }
        for edge in &edges {
            let find = |id: &str| {
                shapes.get(id).ok_or_else(|| {
                    let mut known: Vec<&str> = shapes.keys().map(String::as_str).collect();
                    known.sort_unstable();
                    format!("{}: there is no node or region `{id}` in this panel. Known ids: {}", edge.fields.what, known.join(", "))
                })
            };
            let ends = (find(edge.from)?, find(edge.to)?);
            let (done, total) = pairs.get_mut(&pair(edge)).expect("every pair was counted");
            // 来回的两条按同一个方向错开，不会又叠到一起
            let shift = (*done as f32 - (*total as f32 - 1.) / 2.) * PARALLEL * 2. / (*total as f32 - 1.).max(1.);
            *done += 1;
            let count = seen.entry((edge.from, edge.to)).or_default();
            let line = self.edge(edge, *count, ends, shift)?;
            *count += 1;
            elements.push(line);
        }

        let mut elements = super::aligned(elements);
        place_region_labels(&mut elements, fields.list("regions")?);
        let id = fields.string("id")?;
        let title = fields.string("title")?.map(tex::readable).unwrap_or_default();
        let mut area = render::extent(&elements).unwrap_or_default();
        let letter = id.filter(|_| lettered || !title.is_empty());
        if letter.is_some() || !title.is_empty() {
            let name = id.unwrap_or("figure");
            let (mut x, mut tall, mut heads) = (area.x, 0_f32, Vec::new());
            for (suffix, text, size) in [("letter", letter.unwrap_or_default(), LETTER_SIZE), ("title", title.as_str(), TITLE_SIZE)] {
                if !text.is_empty() {
                    let mut head = self.text(&format!("panel-{name}-{suffix}"), &fields.what, text, size)?;
                    head.x = x;
                    x += head.width + TITLE_GAP * 0.7;
                    tall = tall.max(head.height);
                    heads.push(head);
                }
            }
            for head in &mut heads {
                head.y = area.y - TITLE_GAP - tall / 2. - head.height / 2.;
            }
            elements.extend(heads);
            area = render::extent(&elements).unwrap_or(area);
        }
        move_by(&mut elements, vec2(-area.x, -area.y));
        Ok((elements, vec2(area.w, area.h)))
    }
}

/// 区域的名称写在上边或下边，挑一个空着的地方，都占着就还是原来的样子。双层边框的圆角大，优先写在中间。
fn place_region_labels(elements: &mut [Element], regions: &[Value]) {
    for id in regions.iter().filter_map(|region| region.get("id")?.as_str()) {
        let Some(index) = elements.iter().position(|element| element.id == id && !element.text.is_empty()) else { continue };
        let region = elements[index].clone();
        let plain = region.kind == Kind::Rectangle && region.form().is_none();
        let sides: &[Align] = if plain { &[Align::Start, Align::End, Align::Center] } else { &[Align::Center, Align::Start, Align::End] };
        let spots = [Align::Start, Align::End].into_iter().flat_map(|vertical| sides.iter().map(move |side| (vertical, *side)));
        let free = spots.into_iter().find_map(|(vertical, side)| {
            let mut moved = region.clone();
            (moved.style.vertical_align, moved.style.align) = (Some(vertical), (side != Align::Center).then_some(side));
            let label = layout::label_box(&moved, &layout::layout(&moved, render::measure), render::measure);
            let clear = elements.iter().enumerate().filter(|(other, _)| *other != index).all(|(_, other)| {
                if other.kind.is_linear() {
                    return !route::blocked(&other.absolute_points(), &[label]);
                }
                let area = other.aabb();
                // 整个包着这个区域的底板不算占着；椭圆外接框的四角是空的
                let empty_corner = other.kind == Kind::Ellipse && !label.corners().iter().any(|corner| other.encloses(*corner));
                !area.intersects(label) || empty_corner || area.contains_rect(region.aabb())
            });
            clear.then_some(moved)
        });
        if let Some(moved) = free {
            elements[index] = moved;
        }
    }
}

fn text_size(text: &str, style: &Style) -> (f32, f32) {
    let wide = render::measure(text, style.font_size, style.font).0;
    (wide, text.split('\n').count() as f32 * render::measure("Ag", style.font_size, style.font).1)
}

fn move_by(elements: &mut [Element], by: Vec2) {
    for element in elements {
        (element.x, element.y) = (element.x + by.x, element.y + by.y);
    }
}

/// 格子多大：同一行的节点横着不挨上、同一列的竖着不挨上，连线上的字放得下。
fn cell_size(nodes: &[Node], edges: &[Edge], style: &Style) -> Vec2 {
    let (mut x, mut y) = CELL;
    for (index, a) in nodes.iter().enumerate() {
        for b in &nodes[index + 1..] {
            let (apart, need) = (b.at - a.at, (a.size() + b.size()) * 0.5);
            if apart.x.abs() < SAME && apart.y.abs() >= SAME {
                y = y.max((need.y + GAP.1) / apart.y.abs());
            } else if apart.y.abs() < SAME && apart.x.abs() >= SAME {
                x = x.max((need.x + GAP.0) / apart.x.abs());
            }
        }
    }
    for edge in edges.iter().filter(|edge| !edge.label.is_empty()) {
        let find = |id: &str| nodes.iter().find(|node| node.parts[0].id == id);
        let (Some(a), Some(b)) = (find(edge.from), find(edge.to)) else { continue };
        let (apart, need) = (b.at - a.at, (a.size() + b.size()) * 0.5);
        let (wide, tall) = text_size(&edge.label, &Style { font_size: style.font_size * LABEL_RATIO, ..*style });
        if apart.y.abs() < SAME && apart.x.abs() >= SAME {
            x = x.max((need.x + wide + LABEL_LINE) / apart.x.abs());
        } else if apart.x.abs() < SAME && apart.y.abs() >= SAME {
            y = y.max((need.y + tall + LABEL_LINE * 0.75) / apart.y.abs());
        }
    }
    vec2(x.min(MAX_CELL.0), y.min(MAX_CELL.1))
}

/// 连线接在两个形状的哪里。折线、写明了哪一边的接在边上，其余的中心连中心；`shift` 是往旁边错开多少。
pub(super) fn contacts(from: &Element, to: &Element, arrow: ArrowKind, sides: (Option<&str>, Option<&str>), shift: f32) -> (Vec2, Vec2) {
    if arrow == ArrowKind::Elbow || sides.0.is_some() || sides.1.is_some() {
        let facing = facing(from.aabb(), to.aabb());
        let side = |name: Option<&str>, usual: usize| name.and_then(|name| SIDES.iter().position(|side| *side == name)).unwrap_or(usual);
        return (on_side(from, side(sides.0, facing.0), shift), on_side(to, side(sides.1, facing.1), shift));
    }
    // 中心连中心，落在两头的边上；平行的几条往旁边错开
    let (a, b) = (from.center(), to.center());
    let along = b - a;
    let aside = vec2(-along.y, along.x) * (shift * from.height.min(to.height) / along.length().max(1.));
    (edge_point(from, a + aside, b + aside), edge_point(to, b + aside, a + aside))
}

/// 两个形状相对的两条边，是 [`SIDES`] 里的第几个：左右离得远就用左右两边，否则用上下两边。
fn facing(from: Rect, to: Rect) -> (usize, usize) {
    let (a, b) = (from.center(), to.center());
    let gap_x = (b.x - a.x).abs() - (from.w + to.w) / 2.;
    let gap_y = (b.y - a.y).abs() - (from.h + to.h) / 2.;
    match (gap_x >= gap_y, b.x >= a.x, b.y >= a.y) {
        (true, true, _) => (1, 3),
        (true, false, _) => (3, 1),
        (false, _, true) => (2, 0),
        (false, _, false) => (0, 2),
    }
}

/// 形状某条边上的接点，`shift` 是离中点多远（占边长的比例）。
fn on_side(shape: &Element, side: usize, shift: f32) -> Vec2 {
    let anchor = shape.anchors()[side];
    if shift == 0. {
        return anchor;
    }
    let (center, area) = (shape.center(), shape.aabb());
    let aside = if side.is_multiple_of(2) { vec2(area.w * shift, 0.) } else { vec2(0., area.h * shift) };
    edge_point(shape, center + aside, anchor + aside + (anchor - center) * 0.5)
}

/// 从形状里的 `inside` 往 `toward` 走，在哪里穿出形状的边。
fn edge_point(shape: &Element, inside: Vec2, toward: Vec2) -> Vec2 {
    let (mut near, mut far) = (0_f32, 1_f32);
    let along = toward - inside;
    if !shape.encloses(inside) || shape.encloses(toward) {
        return shape.nearest_on_outline(toward);
    }
    for _ in 0..24 {
        let middle = (near + far) / 2.;
        if shape.encloses(inside + along * middle) { near = middle } else { far = middle }
    }
    inside + along * near
}

/// 画成画布元素。出错时说明里写着是哪一项错了。
pub fn compile(spec: &Value, palette: Palette, look: Look) -> Outcome<Vec<Element>> {
    let content = ["regions", "nodes", "edges"];
    let whole = Fields::of(spec, "The figure".into(), &["title", "width_mm", "panels", "panel_columns", content[0], content[1], content[2]])?;
    let head = if look == Look::Paper { Head::Triangle } else { Head::Arrow };
    let mut pen = Pen::new(palette, look.style(), head, HashSet::new());
    let panels = whole.list("panels")?;
    let mut drawn = Vec::new();
    if panels.is_empty() {
        let fields = Fields { what: "The figure".into(), map: whole.map };
        drawn.push(pen.panel(&fields, false)?);
    } else {
        if let Some(key) = content.iter().find(|key| whole.get(key).is_some()) {
            return Err(format!("The figure: put `{key}` inside the panels, or leave out `panels`"));
        }
        for (index, value) in panels.iter().enumerate() {
            let fields = Fields::of(value, called("Panel", value, index), &["id", "title", content[0], content[1], content[2]])?;
            drawn.push(pen.panel(&fields, panels.len() > 1)?);
        }
    }

    let columns = match whole.get("panel_columns") {
        None => (drawn.len() as f32).sqrt().ceil() as usize,
        Some(value) => value.as_u64().filter(|count| (1..=10).contains(count)).ok_or("The figure: `panel_columns` must be between 1 and 10")? as usize,
    };
    let mut widths = vec![0_f32; columns];
    let mut heights = vec![0_f32; drawn.len().div_ceil(columns)];
    for (index, (_, size)) in drawn.iter().enumerate() {
        let (column, row) = (index % columns, index / columns);
        (widths[column], heights[row]) = (widths[column].max(size.x), heights[row].max(size.y));
    }
    let mut elements = Vec::new();
    for (index, (mut panel, _)) in drawn.into_iter().enumerate() {
        let (column, row) = (index % columns, index / columns);
        let x = widths[..column].iter().map(|width| width + PANEL_GAP.0).sum();
        let y = heights[..row].iter().map(|height| height + PANEL_GAP.1).sum();
        move_by(&mut panel, vec2(x, y));
        elements.extend(panel);
    }
    if let Some(width) = whole.get("width_mm") {
        let mm = width.as_f64().filter(|mm| (30. ..=1000.).contains(mm)).ok_or("The figure: `width_mm` must be between 30 and 1000")? as f32;
        let area = render::extent(&elements).unwrap_or_default().expanded(PAGE_MARGIN);
        // 图小时画框放宽，字印出来不会大得离谱
        let smallest = paper::smallest_text(&elements).unwrap_or(1.);
        let wide = area.w.max(smallest * mm * paper::POINTS_PER_MM / PAGE_POINTS);
        let mut page = pen.element(Kind::Frame, "page", "The figure")?;
        (page.x, page.y) = (area.x - (wide - area.w) / 2., area.y);
        (page.width, page.height) = (wide, area.h);
        page.text = whole.string("title")?.map_or_else(|| format!("{mm} mm"), tex::readable);
        paper::set_width(&mut page, Some(mm));
        elements.insert(0, page);
    }
    let elements = super::aligned(elements);
    debug_assert!(elements.iter().all(|element| element.kind != Kind::Text || layout::layout(element, render::measure).height() > 0.));
    Ok(elements)
}
