//! Mermaid 的 ER 图（erDiagram）转成画布上能继续编辑的图形。
//!
//! 写法按 Mermaid 的文档：关系可以写成符号（`CAR ||--o{ NAMED-DRIVER : allows`），也可以写成文字
//! （`MANUFACTURER only one to zero or more CAR : makes`）；实体可以带显示名（`CAR["Car"]`）；
//! 属性一行是“类型 名字 键 "说明"”，键是 PK、FK、UK，可以用逗号连着写。布局库只认符号写法，
//! 也不认显示名，所以这里自己解析，再按库认的写法生成一份给它画预览。
//!
//! 每个实体是一张表：整块底板、表头写实体名、下面按列写属性，编成一组，点中哪里都是整张表；
//! 关系是连在两张表上的折线，两头画 ER 的数量标记，线上写关系名，非识别关系画虚线。
//! style、classDef（加 class A,B 名字、实体:::名字）写的样式套在表上。
//! 这样拆的思路参考了 mermaid-to-excalidraw（MIT），代码是自己写的。

use super::flow::{self, End};
use crate::whiteboard::core::layout::Measure;
use crate::whiteboard::core::model::{ArrowKind, Bind, Color, Element, FillStyle, Head, Kind, Rect, StrokeStyle, Style, Vec2, vec2};
use super::{Styles, apply_style};
use crate::whiteboard::core::route;
use super::NodeStyle;

const TITLE_SIZE: f32 = 16.;
const ROW_SIZE: f32 = 14.;
/// 表头文字上下留的空、属性区上下留的空、左右留的空、列和列的间隔
const HEADER_PADDING: f32 = 8.;
const BODY_PADDING: f32 = 8.;
const SIDE_PADDING: f32 = 12.;
const COLUMN_GAP: f32 = 14.;
const MIN_WIDTH: f32 = 120.;
const TABLE_FILL: Color = Color::WHITE;
const HEADER_FILL: Color = Color(0xe7, 0xf5, 0xff);
/// 属性说明那一列用淡一点的颜色
const COMMENT_COLOR: Color = Color(0x86, 0x8e, 0x96);
const RELATION_WIDTH: f32 = 1.5;
/// 关系线拐进表之前至少走这么长的直线：放得下数量标记（最长 33）加上圆角
const END_ROOM: f32 = 48.;
/// 自己连自己的关系线往外伸多远
const LOOP_REACH: f32 = 44.;

/// 一头的数量。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Card {
    ZeroOrOne,
    ExactlyOne,
    ZeroOrMore,
    OneOrMore,
}

impl Card {
    fn head(self) -> Head {
        match self {
            Self::ZeroOrOne => Head::ZeroOrOne,
            Self::ExactlyOne => Head::ExactlyOne,
            Self::ZeroOrMore => Head::ZeroOrMany,
            Self::OneOrMore => Head::OneOrMany,
        }
    }

    /// 写在关系左边（第一个实体那头）的符号。
    fn left(self) -> &'static str {
        match self {
            Self::ZeroOrOne => "|o",
            Self::ExactlyOne => "||",
            Self::ZeroOrMore => "}o",
            Self::OneOrMore => "}|",
        }
    }

    fn right(self) -> &'static str {
        match self {
            Self::ZeroOrOne => "o|",
            Self::ExactlyOne => "||",
            Self::ZeroOrMore => "o{",
            Self::OneOrMore => "|{",
        }
    }

    fn from_left(symbol: &str) -> Option<Self> {
        [Self::ZeroOrOne, Self::ExactlyOne, Self::ZeroOrMore, Self::OneOrMore].into_iter().find(|card| card.left() == symbol)
    }

    fn from_right(symbol: &str) -> Option<Self> {
        [Self::ZeroOrOne, Self::ExactlyOne, Self::ZeroOrMore, Self::OneOrMore].into_iter().find(|card| card.right() == symbol)
    }
}

/// 数量的文字写法，长的在前，免得 “1” 先把 “1+” 认走。
const CARD_WORDS: [(&str, Card); 12] = [
    ("one or zero", Card::ZeroOrOne),
    ("zero or one", Card::ZeroOrOne),
    ("one or more", Card::OneOrMore),
    ("one or many", Card::OneOrMore),
    ("zero or more", Card::ZeroOrMore),
    ("zero or many", Card::ZeroOrMore),
    ("only one", Card::ExactlyOne),
    ("many(1)", Card::OneOrMore),
    ("many(0)", Card::ZeroOrMore),
    ("1+", Card::OneOrMore),
    ("0+", Card::ZeroOrMore),
    ("1", Card::ExactlyOne),
];

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Attribute {
    pub kind: String,
    pub name: String,
    /// 写成 “PK, FK” 这样
    pub keys: String,
    pub comment: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entity {
    pub id: String,
    /// 显示的名字，没写显示名时就是 id
    pub label: String,
    pub attributes: Vec<Attribute>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Relation {
    pub from: String,
    pub to: String,
    pub from_card: Card,
    pub to_card: Card,
    /// 识别关系画实线，非识别关系画虚线
    pub identifying: bool,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Er {
    pub entities: Vec<Entity>,
    pub relations: Vec<Relation>,
    pub direction: flow::Direction,
    /// style、classDef、class、:::名字 写的样式
    pub styles: Styles,
}

/// 去掉开头的配置块和注释，第一行是不是 erDiagram。
pub fn is_er(source: &str) -> bool {
    meaningful_lines(source).next().is_some_and(|line| line.to_ascii_lowercase().starts_with("erdiagram"))
}

/// 去掉 “---” 包着的配置块、空行和 %% 注释。
fn meaningful_lines(source: &str) -> impl Iterator<Item = &str> {
    let mut lines = source.lines().map(str::trim).peekable();
    if lines.peek() == Some(&"---") {
        lines.next();
        for line in lines.by_ref() {
            if line == "---" {
                break;
            }
        }
    }
    lines.filter(|line| !line.is_empty() && !line.starts_with("%%"))
}

fn unquote(text: &str) -> String {
    let text = text.trim();
    text.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(text).trim().to_string()
}

/// 实体的写法：`NAME`、`"有空格的名字"`、`NAME[显示名]`、`NAME["显示名"]`。返回 id 和显示名。
fn entity_ref(text: &str) -> Option<(String, Option<String>)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(rest) = text.strip_prefix('"') {
        let end = rest.find('"')?;
        return rest[end + 1..].trim().is_empty().then(|| (rest[..end].to_string(), None));
    }
    // 别名写法 ID[Label] 要整个是这个样子，不然是写错了或者根本不是 ER 图里的东西，不当实体
    if let Some(open) = text.find('[') {
        let id = text[..open].trim();
        let label = text[open + 1..].strip_suffix(']')?;
        return (is_name(id) && !label.contains(']')).then(|| (id.to_string(), Some(unquote(label))));
    }
    is_name(text).then(|| (text.to_string(), None))
}

/// 能不能当实体名：不能有空白，也不能有 Mermaid 里当符号用的字符。
fn is_name(text: &str) -> bool {
    !text.is_empty() && !text.starts_with(['-', '.']) && !text.contains(|character: char| character.is_whitespace() || "[]{}()<>|\"':;,=".contains(character))
}

/// 引号外面的第一个冒号的位置。
fn label_colon(line: &str) -> Option<usize> {
    let mut quoted = false;
    for (index, character) in line.char_indices() {
        match character {
            '"' => quoted = !quoted,
            ':' if !quoted => return Some(index),
            _ => {}
        }
    }
    None
}

/// 关系的两边和连接方式：符号写法或文字写法。返回（左边，左边的数量，是不是识别关系，右边的数量，右边）。
fn split_relation(text: &str) -> Option<(&str, Card, bool, Card, &str)> {
    // 符号：左边两个字符的数量、-- 或 ..、右边两个字符的数量
    let bytes = text.as_bytes();
    for index in 2..bytes.len().saturating_sub(3) {
        let Some(connector) = text.get(index..index + 2) else {
            continue;
        };
        if connector != "--" && connector != ".." {
            continue;
        }
        let (Some(left), Some(right)) = (text.get(index - 2..index), text.get(index + 2..index + 4)) else {
            continue;
        };
        if let (Some(from_card), Some(to_card)) = (Card::from_left(left), Card::from_right(right)) {
            return Some((&text[..index - 2], from_card, connector == "--", to_card, &text[index + 4..]));
        }
    }
    // 文字：“<左边> <数量> to|optionally to <数量> <右边>”
    let lower = text.to_ascii_lowercase();
    let (at, identifying, width) = match lower.find(" optionally to ") {
        Some(at) => (at, false, " optionally to ".len()),
        None => (lower.find(" to ")?, true, " to ".len()),
    };
    let (left, right) = (&text[..at], &text[at + width..]);
    let (left_lower, right_lower) = (&lower[..at], &lower[at + width..]);
    let (from_card, left_entity) = CARD_WORDS.iter().find_map(|(word, card)| {
        let rest = left_lower.trim_end().strip_suffix(word)?;
        rest.ends_with(char::is_whitespace).then(|| (*card, &left[..rest.len()]))
    })?;
    let (to_card, right_entity) = CARD_WORDS.iter().find_map(|(word, card)| {
        let trimmed = right_lower.trim_start();
        let skipped = right_lower.len() - trimmed.len();
        let rest = trimmed.strip_prefix(word)?;
        rest.starts_with(char::is_whitespace).then(|| (*card, &right[skipped + word.len()..]))
    })?;
    Some((left_entity, from_card, identifying, to_card, right_entity))
}

/// 属性一行：类型 名字 键 "说明"。名字前面的 * 也表示主键。
fn attribute(line: &str) -> Option<Attribute> {
    let (body, comment) = match line.find('"') {
        Some(start) => (&line[..start], line[start + 1..].trim_end().trim_end_matches('"').to_string()),
        None => (line, String::new()),
    };
    let mut words = body.split_whitespace();
    let kind = words.next()?.to_string();
    let mut name = words.next().unwrap_or_default().to_string();
    let mut keys: Vec<String> = words.collect::<Vec<_>>().join(" ").split(',').map(|key| key.trim().to_string()).filter(|key| !key.is_empty()).collect();
    if let Some(rest) = name.strip_prefix('*') {
        name = rest.to_string();
        if !keys.iter().any(|key| key == "PK") {
            keys.insert(0, "PK".into());
        }
    }
    Some(Attribute { kind, name, keys: keys.join(", "), comment })
}

pub fn parse(source: &str) -> Er {
    let mut er = Er { entities: Vec::new(), relations: Vec::new(), direction: flow::Direction::Down, styles: Styles::default() };
    let mut current: Option<usize> = None;
    let ensure = |er: &mut Er, id: String, label: Option<String>| -> usize {
        let index = match er.entities.iter().position(|entity| entity.id == id) {
            Some(index) => index,
            None => {
                er.entities.push(Entity { label: id.clone(), id, attributes: Vec::new() });
                er.entities.len() - 1
            }
        };
        if let Some(label) = label.filter(|label| !label.is_empty()) {
            er.entities[index].label = label;
        }
        index
    };
    for line in meaningful_lines(source) {
        // 样式类名（Entity:::name）记下来，不影响结构
        let (line, classes) = strip_class_suffix(line);
        let line = line.as_str();
        for (id, class) in classes {
            er.styles.assign(&id, &class);
        }
        if let Some(index) = current {
            let (inside, closed) = match line.find('}') {
                Some(end) => (&line[..end], true),
                None => (line, false),
            };
            if let Some(attribute) = attribute(inside.trim()) {
                er.entities[index].attributes.push(attribute);
            }
            if closed {
                current = None;
            }
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("erdiagram") || ["title ", "acctitle", "accdescr"].iter().any(|word| lower.starts_with(word)) {
            continue;
        }
        if er.styles.read(line, true) {
            continue;
        }
        if let Some(direction) = lower.strip_prefix("direction ") {
            er.direction = match direction.trim() {
                "lr" => flow::Direction::Right,
                "rl" => flow::Direction::Left,
                "bt" => flow::Direction::Up,
                _ => flow::Direction::Down,
            };
            continue;
        }
        let (relation, label) = match label_colon(line) {
            Some(colon) => (&line[..colon], unquote(&line[colon + 1..])),
            None => (line, String::new()),
        };
        if let Some((left, from_card, identifying, to_card, right)) = split_relation(relation) {
            if let (Some((from, from_label)), Some((to, to_label))) = (entity_ref(left), entity_ref(right)) {
                ensure(&mut er, from.clone(), from_label);
                ensure(&mut er, to.clone(), to_label);
                er.relations.push(Relation { from, to, from_card, to_card, identifying, label });
                continue;
            }
        }
        // 实体：可能后面接着 { 开始写属性，同一行里也可能就写完了
        let (head, block) = match line.find('{') {
            Some(open) => (&line[..open], Some(&line[open + 1..])),
            None => (line, None),
        };
        let Some((id, label)) = entity_ref(head) else {
            continue;
        };
        let index = ensure(&mut er, id, label);
        if let Some(block) = block {
            match block.find('}') {
                Some(end) => {
                    if let Some(attribute) = attribute(block[..end].trim()) {
                        er.entities[index].attributes.push(attribute);
                    }
                }
                None => {
                    if let Some(attribute) = attribute(block.trim()) {
                        er.entities[index].attributes.push(attribute);
                    }
                    current = Some(index);
                }
            }
        }
    }
    er
}

/// 去掉实体后面的 :::样式类名，返回去掉后的一行和（实体、样式类名）。
fn strip_class_suffix(line: &str) -> (String, Vec<(String, String)>) {
    let name_character = |character: char| character.is_alphanumeric() || character == '_' || character == '-';
    let mut result = String::with_capacity(line.len());
    let mut classes = Vec::new();
    let mut rest = line;
    while let Some(at) = rest.find(":::") {
        result.push_str(&rest[..at]);
        let tail = &rest[at + 3..];
        let end = tail.find(|character: char| !name_character(character)).unwrap_or(tail.len());
        // 前面那个实体：p[Person] 取 p
        let before = result.trim_end();
        let before = before.strip_suffix(']').and_then(|inner| inner.rfind('[').map(|open| &inner[..open])).unwrap_or(before);
        let start = before.char_indices().rev().find(|(_, character)| !name_character(*character)).map_or(0, |(at, character)| at + character.len_utf8());
        if start < before.len() && end > 0 {
            classes.push((before[start..].to_string(), tail[..end].to_string()));
        }
        rest = &tail[end..];
    }
    result.push_str(rest);
    (result, classes)
}

/// 一张表的大小和各部分：表头高、每列的宽、行高。
struct Table {
    size: Vec2,
    header: f32,
    columns: Vec<(Vec<String>, f32, bool)>,
    row: f32,
}

fn table(entity: &Entity, style: &Style, measure: Measure) -> Table {
    let title = measure(&entity.label, TITLE_SIZE, style.font);
    let row = measure("Ag", ROW_SIZE, style.font).1;
    let cells = |pick: fn(&Attribute) -> &String| entity.attributes.iter().map(|attribute| pick(attribute).clone()).collect::<Vec<_>>();
    let mut columns = Vec::new();
    for (lines, faint) in [
        (cells(|attribute| &attribute.kind), false),
        (cells(|attribute| &attribute.name), false),
        (cells(|attribute| &attribute.keys), false),
        (cells(|attribute| &attribute.comment), true),
    ] {
        // 一整列都空着就不留
        if lines.iter().all(String::is_empty) {
            continue;
        }
        let width = lines.iter().map(|line| measure(line, ROW_SIZE, style.font).0).fold(0., f32::max);
        columns.push((lines, width, faint));
    }
    let content = columns.iter().map(|(_, width, _)| *width).sum::<f32>() + COLUMN_GAP * columns.len().saturating_sub(1) as f32;
    let width = (title.0 + SIDE_PADDING * 2.).max(content + SIDE_PADDING * 2.).max(MIN_WIDTH);
    let header = title.1 + HEADER_PADDING * 2.;
    let body = if entity.attributes.is_empty() { 0. } else { row * entity.attributes.len() as f32 + BODY_PADDING * 2. };
    Table { size: vec2(width, header + body), header, columns, row }
}

/// 转成画布元素。style 是画布当前的样式：颜色、手绘程度、字体跟着它。
pub fn elements(er: &Er, style: Style, measure: Measure) -> Vec<Element> {
    let style = Style { background: None, stroke_style: StrokeStyle::Solid, opacity: 100, round: false, ..style };
    let tables: Vec<Table> = er.entities.iter().map(|entity| table(entity, &style, measure)).collect();
    let index_of = |id: &str| er.entities.iter().position(|entity| entity.id == id);
    let linked: Vec<(usize, usize, usize)> =
        er.relations.iter().enumerate().filter_map(|(index, relation)| Some((index, index_of(&relation.from)?, index_of(&relation.to)?))).collect();
    let placed = flow::layout(&flow::Graph {
        nodes: tables.iter().map(|table| flow::Node { size: table.size, group: None }).collect(),
        groups: Vec::new(),
        edges: linked.iter().map(|(_, from, to)| (End::Node(*from), End::Node(*to))).collect(),
        peers: Vec::new(),
        direction: er.direction,
        // 两头的数量标记要一段直线放
        margin: END_ROOM,
        label_room: 0.,
        // 两张表之间并排几条关系时，线上的字不叠在一起
        labels: linked
            .iter()
            .map(|(index, _, _)| {
                let label = &er.relations[*index].label;
                let lines = label.lines().count();
                match er.direction {
                    _ if label.trim().is_empty() => 0.,
                    flow::Direction::Down | flow::Direction::Up => label.lines().map(|line| measure(line, ROW_SIZE, style.font).0).fold(0., f32::max),
                    flow::Direction::Right | flow::Direction::Left => measure("Ag", ROW_SIZE, style.font).1 * lines as f32,
                }
            })
            .collect(),
    });

    let mut seed = 1;
    let mut next = |kind: Kind, id: String| {
        seed += 1;
        Element::new(kind, id, seed, style, vec2(0., 0.))
    };
    let mut elements = Vec::new();
    for (index, (entity, table)) in er.entities.iter().zip(&tables).enumerate() {
        let area = placed.nodes[index];
        let group = vec![format!("entity-group-{index}")];
        // 整块底板：关系连在它上面。实心的，点表格中间也能选中
        // 写了 style、classDef 的表：填充给整张表，描边、线宽、虚线给边框，color 给字
        let look = er.styles.of(&entity.id, &NodeStyle::default());
        let ink = look.as_ref().and_then(|look| look.text_color.as_deref()).and_then(|color| Color::parse(color.trim()));
        let mut body = next(Kind::Rectangle, format!("entity-{index}"));
        (body.x, body.y, body.width, body.height) = (area.x, area.y, area.w, area.h);
        body.style.background = Some(TABLE_FILL);
        body.style.fill = FillStyle::Solid;
        if entity.attributes.is_empty() {
            // 没有属性：整块就是表头
            body.style.background = Some(HEADER_FILL);
            body.text = entity.label.clone();
            body.style.font_size = TITLE_SIZE;
            if let Some(look) = &look {
                apply_style(&mut body, look);
            }
            elements.push(body);
            continue;
        }
        if let Some(look) = &look {
            apply_style(&mut body, look);
        }
        body.groups = group.clone();
        elements.push(body);
        let mut header = next(Kind::Rectangle, format!("entity-{index}-head"));
        (header.x, header.y, header.width, header.height) = (area.x, area.y, area.w, table.header);
        header.style.background = Some(HEADER_FILL);
        header.style.fill = FillStyle::Solid;
        header.style.font_size = TITLE_SIZE;
        header.text = entity.label.clone();
        header.groups = group.clone();
        if let Some(look) = &look {
            apply_style(&mut header, look);
        }
        elements.push(header);
        let mut x = area.x + SIDE_PADDING;
        for (column, (lines, width, faint)) in table.columns.iter().enumerate() {
            let mut text = next(Kind::Text, format!("entity-{index}-column-{column}"));
            (text.x, text.y) = (x, area.y + table.header + BODY_PADDING);
            (text.width, text.height) = (*width, table.row * lines.len() as f32);
            text.style.font_size = ROW_SIZE;
            if *faint {
                text.style.stroke = COMMENT_COLOR;
            } else if let Some(ink) = ink {
                text.style.stroke = ink;
            }
            text.text = lines.join("\n");
            text.groups = group.clone();
            elements.push(text);
            x += width + COLUMN_GAP;
        }
    }

    let body_of = |entity: usize| {
        let id = format!("entity-{entity}");
        elements.iter().find(|element| element.id == id).cloned()
    };
    let mut relations = Vec::new();
    for ((index, from, to), points) in linked.iter().zip(&placed.edges) {
        let relation = &er.relations[*index];
        let (Some(start), Some(end)) = (body_of(*from), body_of(*to)) else {
            continue;
        };
        let (start_area, end_area) = (start.bounds(), end.bounds());
        let points: Vec<Vec2> = if from == to {
            // 自己连自己：绕一个够大的环，每段都放得下数量标记
            route::self_loop(start_area, LOOP_REACH)
        } else if points.len() >= 2 {
            points.clone()
        } else {
            let (exit, entry) = facing(start_area, end_area);
            let others: Vec<Rect> = placed.nodes.iter().copied().filter(|area| *area != start_area && *area != end_area).collect();
            route::elbow(route::End { point: exit, shape: Some(start_area) }, route::End { point: entry, shape: Some(end_area) }, &others)
        };
        let mut line = next(Kind::Arrow, format!("relation-{index}"));
        line.set_absolute_points(&points);
        line.start_head = Some(relation.from_card.head());
        line.end_head = Some(relation.to_card.head());
        line.style.arrow = ArrowKind::Elbow;
        line.style.round = true;
        line.style.stroke_width = line.style.stroke_width.min(RELATION_WIDTH);
        line.style.font_size = ROW_SIZE;
        if !relation.identifying {
            line.style.stroke_style = StrokeStyle::Dashed;
        }
        line.text = relation.label.clone();
        let bind = |target: &Element, point: Vec2| Some(Bind { id: target.id.clone(), ratio: target.ratio_of(point) });
        line.start_bind = bind(&start, points[0]);
        line.end_bind = bind(&end, points[points.len() - 1]);
        relations.push(line);
    }
    elements.extend(relations);
    elements
}

/// 两个矩形相对的两条边的中点。
fn facing(start: Rect, end: Rect) -> (Vec2, Vec2) {
    let (a, b) = (start.center(), end.center());
    let gap_x = (b.x - a.x).abs() - (start.w + end.w) / 2.;
    let gap_y = (b.y - a.y).abs() - (start.h + end.h) / 2.;
    if gap_x >= gap_y {
        let sign = if b.x >= a.x { 1. } else { -1. };
        (vec2(a.x + sign * start.w / 2., a.y), vec2(b.x - sign * end.w / 2., b.y))
    } else {
        let sign = if b.y >= a.y { 1. } else { -1. };
        (vec2(a.x, a.y + sign * start.h / 2.), vec2(b.x, b.y - sign * end.h / 2.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用户给的例子，原样。
    const CARS: &str = "erDiagram
  CAR ||--o{ NAMED-DRIVER : allows
  CAR {
    string registrationNumber PK
    string make
    string model
    string[] parts
  }
  PERSON ||--o{ NAMED-DRIVER : is
  PERSON {
    string driversLicense PK \"The license #\"
    string(99) firstName \"Only 99 characters are allowed\"
    string lastName
    string phone UK
    int age
  }
  NAMED-DRIVER {
    string carRegistrationNumber PK, FK
    string driverLicence PK, FK
  }
  MANUFACTURER only one to zero or more CAR : makes";

    #[test]
    fn the_cars_example_is_read_completely() {
        assert!(is_er(CARS));
        let er = parse(CARS);
        let ids: Vec<&str> = er.entities.iter().map(|entity| entity.id.as_str()).collect();
        assert_eq!(ids, vec!["CAR", "NAMED-DRIVER", "PERSON", "MANUFACTURER"]);
        assert_eq!(er.relations.len(), 3);
        let makes = &er.relations[2];
        assert_eq!((makes.from.as_str(), makes.to.as_str(), makes.from_card, makes.to_card), ("MANUFACTURER", "CAR", Card::ExactlyOne, Card::ZeroOrMore));
        assert!(makes.identifying && makes.label == "makes");
        let person = &er.entities[2];
        assert_eq!(
            person.attributes[1],
            Attribute { kind: "string(99)".into(), name: "firstName".into(), keys: String::new(), comment: "Only 99 characters are allowed".into() }
        );
        assert_eq!(person.attributes[0].comment, "The license #");
        assert_eq!(person.attributes[3].keys, "UK");
        assert_eq!(er.entities[1].attributes[0].keys, "PK, FK");
        assert_eq!(er.entities[0].attributes[3].kind, "string[]");
    }

    #[test]
    fn word_and_symbol_cardinalities_and_aliases() {
        let source = "erDiagram
    PODCAST[\"PODCAST (2 rows)\"] {
        string podcast_id PK
    }
    PODCAST ||--o{ EPISODE : \"contains\"
    CAR 1 to zero or more NAMED-DRIVER : allows
    PERSON many(0) optionally to 0+ NAMED-DRIVER : is
    A |o..|{ B : x
    p[Person] }|--|| c[\"Customer Account\"] : owns
    \"with space\" one or zero to 1+ B
    A[开始] --> B{条件成立?}
    B -->|是| C[处理]";
        let er = parse(source);
        assert_eq!(er.entities[0].label, "PODCAST (2 rows)");
        let relations: Vec<(&str, &str, Card, Card, bool)> = er
            .relations
            .iter()
            .map(|relation| (relation.from.as_str(), relation.to.as_str(), relation.from_card, relation.to_card, relation.identifying))
            .collect();
        assert_eq!(
            relations,
            vec![
                ("PODCAST", "EPISODE", Card::ExactlyOne, Card::ZeroOrMore, true),
                ("CAR", "NAMED-DRIVER", Card::ExactlyOne, Card::ZeroOrMore, true),
                ("PERSON", "NAMED-DRIVER", Card::ZeroOrMore, Card::ZeroOrMore, false),
                ("A", "B", Card::ZeroOrOne, Card::OneOrMore, false),
                ("p", "c", Card::OneOrMore, Card::ExactlyOne, true),
                ("with space", "B", Card::ZeroOrOne, Card::OneOrMore, true),
            ]
        );
        // 混进来的流程图写法不当成实体
        let ids: Vec<&str> = er.entities.iter().map(|entity| entity.id.as_str()).collect();
        assert_eq!(ids, vec!["PODCAST", "EPISODE", "CAR", "NAMED-DRIVER", "PERSON", "A", "B", "p", "c", "with space"]);
        assert_eq!(er.relations[0].label, "contains");
        assert_eq!(er.entities.iter().find(|entity| entity.id == "c").unwrap().label, "Customer Account");
    }

    #[test]
    fn entities_become_grouped_tables_and_relations_carry_cardinalities() {
        let er = parse(CARS);
        let elements = elements(&er, Style::default(), crate::whiteboard::core::layout::tests::measure);
        let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap();
        // 有属性的实体：底板、表头、几列文字，编成一组
        let car: Vec<&Element> = elements.iter().filter(|element| element.groups == vec!["entity-group-0".to_string()]).collect();
        // 类型、名字、键三列，说明那一列全空不留
        assert_eq!(car.len(), 2 + 3);
        assert_eq!(find("entity-0-head").text, "CAR");
        assert_eq!(find("entity-0-column-0").text, "string\nstring\nstring\nstring[]");
        let body = find("entity-0");
        assert!(body.style.background.is_some() && body.bounds().contains_rect(find("entity-0-column-1").bounds()));
        // PERSON 有说明那一列
        assert_eq!(find("entity-2-column-3").text, "The license #\nOnly 99 characters are allowed\n\n\n");
        // 没有属性的 MANUFACTURER 只有一块
        assert_eq!(find("entity-3").text, "MANUFACTURER");
        assert!(find("entity-3").groups.is_empty());
        // 关系连在两张表的底板上，两头是数量标记，写着关系名
        let makes = find("relation-2");
        assert_eq!(makes.start_bind.as_ref().unwrap().id, "entity-3");
        assert_eq!(makes.end_bind.as_ref().unwrap().id, "entity-0");
        assert_eq!((makes.start_head, makes.end_head), (Some(Head::ExactlyOne), Some(Head::ZeroOrMany)));
        assert_eq!(makes.text, "makes");
        assert!(route::orthogonal(&makes.absolute_points()));
        // 表和表不重叠
        let bodies: Vec<Rect> = (0..4).map(|index| find(&format!("entity-{index}")).bounds()).collect();
        for (index, a) in bodies.iter().enumerate() {
            assert!(bodies[index + 1..].iter().all(|b| !a.intersects(*b)), "{bodies:?}");
        }
    }

    /// style、classDef 加 class A,B 名字、实体后面的 :::名字 都能给表上样式。
    #[test]
    fn styles_color_the_tables() {
        let er = parse(
            "erDiagram
  CUSTOMER ||--o{ ORDER : places
  CUSTOMER {
    string name
  }
  ORDER:::warm
  p[Person]:::warm ||--|| CUSTOMER : is
  LINE-ITEM {
    int qty
  }
  classDef warm fill:#fff3e0,stroke:#e65100,color:#e65100
  class LINE-ITEM warm
  style CUSTOMER fill:#e1f5fe,stroke:#01579b,stroke-width:2px,color:#0b7285
",
        );
        assert_eq!(er.entities.iter().map(|entity| entity.id.as_str()).collect::<Vec<_>>(), vec!["CUSTOMER", "ORDER", "p", "LINE-ITEM"]);
        let elements = elements(&er, Style::default(), crate::whiteboard::core::layout::tests::measure);
        let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("{id}"));
        let color = |hex: &str| Color::parse(hex).unwrap();
        // style：底板和表头都换了填充、描边、线宽，表头的字和属性用写的颜色
        for id in ["entity-0", "entity-0-head"] {
            let part = find(id);
            assert_eq!((part.style.background, part.style.stroke, part.style.stroke_width), (Some(color("#e1f5fe")), color("#01579b"), 2.), "{id}");
        }
        assert_eq!(find("entity-0-head").text_color, Some(color("#0b7285")));
        assert_eq!(find("entity-0-column-0").style.stroke, color("#0b7285"));
        // :::名字、class A 名字分到的样式类；没有属性的表整块换颜色
        for id in ["entity-1", "entity-2", "entity-3", "entity-3-head"] {
            assert_eq!((find(id).style.background, find(id).style.stroke), (Some(color("#fff3e0")), color("#e65100")), "{id}");
        }
        assert_eq!(find("entity-3-column-0").style.stroke, color("#e65100"));
        // 样式语句不会变成实体
        assert_eq!(er.entities.len(), 4);
        assert_eq!(strip_class_suffix("p[Person]:::warm ||--|| C:::cold : is").1, vec![("p".to_string(), "warm".to_string()), ("C".to_string(), "cold".to_string())]);
    }

    #[test]
    fn a_self_relation_loops_back_onto_its_table() {
        let er = parse("erDiagram\n  CATEGORIES ||--o{ CATEGORIES : parent_of\n  CATEGORIES {\n    int id PK\n  }");
        let elements = elements(&er, Style::default(), crate::whiteboard::core::layout::tests::measure);
        let line = elements.iter().find(|element| element.id == "relation-0").unwrap();
        let points = line.absolute_points();
        assert!(points.len() >= 3 && route::orthogonal(&points), "{points:?}");
        // 两头都有一段放得下数量标记的直线
        let (first, last) = ((points[1] - points[0]).length(), (points[points.len() - 1] - points[points.len() - 2]).length());
        assert!(first >= 40. && last >= 40., "{points:?}");
        assert_eq!(line.start_bind.as_ref().unwrap().id, line.end_bind.as_ref().unwrap().id);
    }
}
