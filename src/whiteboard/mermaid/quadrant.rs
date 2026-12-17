//! Mermaid 象限图：自己解析、自己排，转成能编辑的图形。
//!
//! 布局库不认点后面的 radius、color 和 :::class，点直接丢了，所以自己来。
//! 四个象限是四块浅灰的方块，名字写在里面（有点时写在上边，没点时写在正中）；
//! 横轴的两头写在下面，竖轴的两头竖着写在左边；每个点是一个实心圆，名字写在下面，和点一组。
//! 配色参考 mermaid-to-excalidraw（MIT），都是 Excalidraw 调色板里的颜色。

use std::collections::HashMap;
use std::f32::consts::FRAC_PI_2;

use crate::whiteboard::core::layout::Measure;
use crate::whiteboard::core::model::{Color, Element, FillStyle, Kind, StrokeStyle, Style, vec2};

const TITLE_SIZE: f32 = 20.;
const LABEL_SIZE: f32 = 16.;
const TEXT_SIZE: f32 = 14.;
/// 整块方格多大
const GRID: f32 = 480.;
/// 字离方格、离点多远；象限名字离上边多远
const GAP: f32 = 10.;
const POINT_RADIUS: f32 = 5.;
/// 配置了图的大小时，留给轴上的字和标题的地方；方格最小多大
const AXIS_ROOM: f32 = 60.;
const GRID_MIN: f32 = 160.;
const QUADRANT_FILL: Color = Color(0xf1, 0xf3, 0xf5);
const QUADRANT_STROKE: Color = Color(0xad, 0xb5, 0xbd);
const POINT_COLOR: Color = Color(0x19, 0x71, 0xc2);
const MUTED: Color = Color(0x86, 0x8e, 0x96);

/// 点的样子：classDef 或者点后面写的。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Look {
    pub radius: Option<f32>,
    pub color: Option<Color>,
    pub stroke: Option<Color>,
    pub stroke_width: Option<f32>,
}

impl Look {
    fn read(&mut self, text: &str) {
        for item in text.split(',') {
            let Some((key, value)) = item.split_once(':') else {
                continue;
            };
            let value = value.trim().trim_end_matches("px");
            match key.trim() {
                "radius" => self.radius = value.parse().ok(),
                "color" => self.color = Color::parse(value),
                "stroke-color" => self.stroke = Color::parse(value),
                "stroke-width" => self.stroke_width = value.parse().ok(),
                _ => {}
            }
        }
    }

    /// 自己写的盖过 classDef 的。
    fn over(self, base: Look) -> Look {
        Look {
            radius: self.radius.or(base.radius),
            color: self.color.or(base.color),
            stroke: self.stroke.or(base.stroke),
            stroke_width: self.stroke_width.or(base.stroke_width),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub look: Look,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Quadrant {
    pub title: String,
    /// 横轴左、右，竖轴下、上
    pub x_axis: (String, String),
    pub y_axis: (String, String),
    /// quadrant-1 到 quadrant-4：右上、左上、左下、右下
    pub names: [String; 4],
    pub points: Vec<Point>,
    /// 配置里的 chartWidth、chartHeight（方格按它缩放）；横轴写在上面、竖轴写在右边
    pub size: Option<(f32, f32)>,
    pub x_top: bool,
    pub y_right: bool,
}

/// 配置（front matter 的 quadrantChart: 或 %%{init}%%）里的大小和轴的位置。
pub fn configure(quadrant: &mut Quadrant, config: &str) {
    let number = |key: &str| super::setting(config, key).and_then(|value| value.parse::<f32>().ok());
    if let (Some(width), Some(height)) = (number("chartWidth"), number("chartHeight")) {
        // 图的大小里还有轴上的字和标题，方格小一些
        quadrant.size = Some(((width - AXIS_ROOM).max(GRID_MIN), (height - AXIS_ROOM).max(GRID_MIN)));
    }
    quadrant.x_top = super::setting(config, "xAxisPosition").is_some_and(|value| value == "top");
    quadrant.y_right = super::setting(config, "yAxisPosition").is_some_and(|value| value == "right");
}

/// 第一行有内容的是不是 quadrantChart。
pub fn is_quadrant(source: &str) -> bool {
    source
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("%%"))
        .is_some_and(|line| line.starts_with("quadrantChart"))
}

fn unquote(text: &str) -> String {
    text.trim().trim_matches('"').trim().to_string()
}

/// 轴：A --> B，或者只写 A。
fn axis(text: &str) -> (String, String) {
    match text.split_once("-->") {
        Some((low, high)) => (unquote(low), unquote(high)),
        None => (unquote(text), String::new()),
    }
}

pub fn parse(source: &str) -> Quadrant {
    let mut quadrant = Quadrant::default();
    let mut classes: HashMap<String, Look> = HashMap::new();
    let mut points: Vec<(Point, Option<String>)> = Vec::new();
    for raw in source.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") || line.starts_with("quadrantChart") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let rest = |word: &str| line[word.len()..].trim();
        if lower.starts_with("title ") {
            quadrant.title = unquote(rest("title"));
        } else if lower.starts_with("x-axis") {
            quadrant.x_axis = axis(rest("x-axis"));
        } else if lower.starts_with("y-axis") {
            quadrant.y_axis = axis(rest("y-axis"));
        } else if let Some(number) = ["quadrant-1", "quadrant-2", "quadrant-3", "quadrant-4"].iter().position(|word| lower.starts_with(word)) {
            quadrant.names[number] = unquote(rest("quadrant-1"));
        } else if lower.starts_with("classdef ") {
            let rest = rest("classDef");
            let (name, props) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let mut look = Look::default();
            look.read(props);
            classes.insert(name.to_string(), look);
        } else if let (Some(open), Some(close)) = (line.find('['), line.find(']')) {
            // 名字:::类: [x, y] radius: 10, color: #f00
            if close < open {
                continue;
            }
            let head = line[..open].trim().trim_end_matches(':').trim();
            let (name, class) = match head.split_once(":::") {
                Some((name, class)) => (name, Some(class.trim().to_string())),
                None => (head, None),
            };
            let numbers: Vec<f32> = line[open + 1..close].split(',').filter_map(|value| value.trim().parse().ok()).collect();
            let [x, y] = numbers[..] else {
                continue;
            };
            let mut look = Look::default();
            look.read(&line[close + 1..]);
            points.push((Point { name: unquote(name), x: x.clamp(0., 1.), y: y.clamp(0., 1.), look }, class));
        }
    }
    quadrant.points = points
        .into_iter()
        .map(|(mut point, class)| {
            if let Some(base) = class.and_then(|class| classes.get(&class).copied()) {
                point.look = point.look.over(base);
            }
            point
        })
        .collect();
    quadrant
}

pub fn elements(quadrant: &Quadrant, style: Style, measure: Measure) -> Vec<Element> {
    let style = Style { background: None, stroke_style: StrokeStyle::Solid, opacity: 100, round: false, ..style };
    let font = style.font;
    let line_height = |size: f32| measure("Ag", size, font).1;
    let width_of = |text: &str, size: f32| text.lines().map(|line| measure(line, size, font).0).fold(0., f32::max);
    let mut seed = 1;
    let mut next = |kind: Kind, id: String| {
        seed += 1;
        Element::new(kind, id, seed, style, vec2(0., 0.))
    };
    let text = |next: &mut dyn FnMut(Kind, String) -> Element, id: String, content: &str, size: f32, center: (f32, f32), color: Color| {
        let mut element = next(Kind::Text, id);
        element.text = content.to_string();
        element.style.font_size = size;
        element.style.stroke = color;
        (element.width, element.height) = (width_of(content, size), line_height(size) * content.lines().count().max(1) as f32);
        (element.x, element.y) = (center.0 - element.width / 2., center.1 - element.height / 2.);
        element
    };
    let ink = style.stroke;
    let (width, height) = quadrant.size.unwrap_or((GRID, GRID));
    let (half_w, half_h) = (width / 2., height / 2.);
    // 轴上的字占的地方：竖轴的字竖着写在左边（或右边），横轴的字写在下面（或上面）
    let has_x = !quadrant.x_axis.0.is_empty() || !quadrant.x_axis.1.is_empty();
    let has_y = !quadrant.y_axis.0.is_empty() || !quadrant.y_axis.1.is_empty();
    let axis_room = line_height(TEXT_SIZE) + GAP * 2.;
    let left = if has_y && !quadrant.y_right { axis_room } else { 0. };
    let title_room = if quadrant.title.is_empty() { 0. } else { line_height(TITLE_SIZE) + GAP * 2. };
    let top = title_room + if has_x && quadrant.x_top { axis_room } else { 0. };
    let mut elements = Vec::new();
    if !quadrant.title.is_empty() {
        elements.push(text(&mut next, "quadrant-title".into(), &quadrant.title, TITLE_SIZE, (left + half_w, line_height(TITLE_SIZE) / 2.), ink));
    }
    // 四个象限：1 右上、2 左上、3 左下、4 右下
    let corners = [(left + half_w, top), (left, top), (left, top + half_h), (left + half_w, top + half_h)];
    let middle = quadrant.points.is_empty();
    for (number, (x, y)) in corners.into_iter().enumerate() {
        let mut area = next(Kind::Rectangle, format!("quadrant-{}", number + 1));
        (area.x, area.y, area.width, area.height) = (x, y, half_w, half_h);
        area.style.background = Some(QUADRANT_FILL);
        area.style.fill = FillStyle::Solid;
        area.style.stroke = QUADRANT_STROKE;
        area.style.stroke_width = 1.;
        elements.push(area);
    }
    let mut labels = Vec::new();
    for (number, (x, y)) in corners.into_iter().enumerate() {
        let name = &quadrant.names[number];
        if name.is_empty() {
            continue;
        }
        // 有点的时候名字写在上边，免得压着点
        let center_y = if middle { y + half_h / 2. } else { y + GAP + line_height(LABEL_SIZE) / 2. };
        labels.push(text(&mut next, format!("quadrant-{}-label", number + 1), name, LABEL_SIZE, (x + half_w / 2., center_y), ink));
    }
    // 横轴：左右两半各写一个；只写了一个就写在正中
    let x_line = if quadrant.x_top { top - GAP - line_height(TEXT_SIZE) / 2. } else { top + height + GAP + line_height(TEXT_SIZE) / 2. };
    match &quadrant.x_axis {
        (low, high) if !high.is_empty() => {
            labels.push(text(&mut next, "x-axis-low".into(), low, TEXT_SIZE, (left + half_w / 2., x_line), MUTED));
            labels.push(text(&mut next, "x-axis-high".into(), high, TEXT_SIZE, (left + half_w * 1.5, x_line), MUTED));
        }
        (low, _) if !low.is_empty() => labels.push(text(&mut next, "x-axis-low".into(), low, TEXT_SIZE, (left + half_w, x_line), MUTED)),
        _ => {}
    }
    // 竖轴：竖着写，从下往上读
    let beside = if quadrant.y_right { left + width + GAP + line_height(TEXT_SIZE) / 2. } else { left - GAP - line_height(TEXT_SIZE) / 2. };
    let vertical = |next: &mut dyn FnMut(Kind, String) -> Element, id: &str, content: &str, center_y: f32| {
        let mut element = text(next, id.into(), content, TEXT_SIZE, (beside, center_y), MUTED);
        element.angle = -FRAC_PI_2;
        element
    };
    match &quadrant.y_axis {
        (low, high) if !high.is_empty() => {
            labels.push(vertical(&mut next, "y-axis-low", low, top + half_h * 1.5));
            labels.push(vertical(&mut next, "y-axis-high", high, top + half_h / 2.));
        }
        (low, _) if !low.is_empty() => labels.push(vertical(&mut next, "y-axis-low", low, top + half_h)),
        _ => {}
    }
    // 点：实心圆
    let mut dots = Vec::new();
    for (index, point) in quadrant.points.iter().enumerate() {
        let radius = point.look.radius.unwrap_or(POINT_RADIUS).max(1.);
        let center = (left + point.x * width, top + (1. - point.y) * height);
        let mut dot = next(Kind::Ellipse, format!("point-{index}"));
        (dot.x, dot.y, dot.width, dot.height) = (center.0 - radius, center.1 - radius, radius * 2., radius * 2.);
        let fill = point.look.color.unwrap_or(POINT_COLOR);
        dot.style.background = Some(fill);
        dot.style.fill = FillStyle::Solid;
        dot.style.stroke = point.look.stroke.unwrap_or(fill);
        dot.style.stroke_width = point.look.stroke_width.unwrap_or(1.);
        dot.groups = vec![format!("point-{index}-group")];
        dots.push(dot);
    }
    // 名字默认写在点下面；压着别的名字或别的点时依次试上面、右边、左边
    let mut taken: Vec<crate::whiteboard::core::model::Rect> = dots.iter().map(Element::bounds).collect();
    let mut names = Vec::new();
    for (index, point) in quadrant.points.iter().enumerate().filter(|(_, point)| !point.name.is_empty()) {
        let area = dots[index].bounds();
        let (w, h) = (width_of(&point.name, TEXT_SIZE), line_height(TEXT_SIZE) * point.name.lines().count().max(1) as f32);
        let (cx, cy) = (area.x + area.w / 2., area.y + area.h / 2.);
        let spots = [
            (cx, area.bottom() + GAP / 2. + h / 2.),
            (cx, area.y - GAP / 2. - h / 2.),
            (area.right() + GAP / 2. + w / 2., cy),
            (area.x - GAP / 2. - w / 2., cy),
        ];
        let rect_at = |(x, y): (f32, f32)| crate::whiteboard::core::model::Rect { x: x - w / 2., y: y - h / 2., w, h };
        let own = area;
        let spot = spots.into_iter().find(|spot| taken.iter().all(|other| *other == own || !other.intersects(rect_at(*spot)))).unwrap_or(spots[0]);
        let mut name = text(&mut next, format!("point-{index}-label"), &point.name, TEXT_SIZE, spot, ink);
        name.groups = dots[index].groups.clone();
        taken.push(name.bounds());
        names.push(name);
    }
    elements.extend(labels);
    elements.extend(dots);
    elements.extend(names);
    elements
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::layout::tests::measure;

    const SAMPLE: &str = "quadrantChart
    title Backlog
    x-axis Low effort --> High effort
    y-axis Low impact --> High impact
    quadrant-1 Big bets
    quadrant-2 Quick wins
    quadrant-3 Fill-ins
    quadrant-4 Money pits
    SSO login:::platform: [0.667, 0.889] radius: 10
    Dark mode: [0.2, 0.4] color: #ff3300, stroke-color: #000000, stroke-width: 2px
    classDef platform color: #2563eb, stroke-color: #1e3a8a
";

    #[test]
    fn axes_quadrants_and_styled_points_are_read() {
        assert!(is_quadrant(SAMPLE));
        let quadrant = parse(SAMPLE);
        assert_eq!(quadrant.x_axis, ("Low effort".to_string(), "High effort".to_string()));
        assert_eq!(quadrant.names[1], "Quick wins");
        assert_eq!(quadrant.points.len(), 2);
        let sso = &quadrant.points[0];
        assert_eq!((sso.name.as_str(), sso.x, sso.y), ("SSO login", 0.667, 0.889));
        // classDef 写在后面也算；点自己写的半径留着
        assert_eq!(sso.look, Look { radius: Some(10.), color: Color::parse("#2563eb"), stroke: Color::parse("#1e3a8a"), stroke_width: None });
        assert_eq!(quadrant.points[1].look.stroke_width, Some(2.));
    }

    #[test]
    fn points_sit_in_their_quadrants() {
        let elements = elements(&parse(SAMPLE), Style::default(), measure);
        let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap_or_else(|| panic!("{id}"));
        // SSO 在右上（第一象限），Dark mode 在左下（第三象限）
        assert!(find("quadrant-1").bounds().contains(find("point-0").center()));
        assert!(find("quadrant-3").bounds().contains(find("point-1").center()));
        assert_eq!(find("point-0").width, 20.);
        assert_eq!(find("point-1").style.background, Color::parse("#ff3300"));
        // 名字在点下面，和点一组
        let label = find("point-0-label");
        assert!(label.y > find("point-0").y && label.groups == find("point-0").groups);
        // 象限名字写在方块里，竖轴的字竖着
        assert!(find("quadrant-2").bounds().contains_rect(find("quadrant-2-label").bounds()));
        assert!(find("y-axis-high").angle != 0. && find("y-axis-high").center().x < find("quadrant-2").x);
        assert!(find("x-axis-high").center().x > find("quadrant-4").x);
    }

    #[test]
    fn names_of_close_points_do_not_cover_each_other() {
        let quadrant = parse("quadrantChart\n  Keyboard shortcuts: [0.111, 0.222]\n  Push reminders: [0.222, 0.222]\n");
        let elements = elements(&quadrant, Style::default(), measure);
        let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap().bounds();
        assert!(!find("point-0-label").intersects(find("point-1-label")));
        assert!(!find("point-1-label").intersects(find("point-0")) && !find("point-0-label").intersects(find("point-1")));
    }

    #[test]
    fn size_and_axis_positions_come_from_the_configuration() {
        let mut quadrant = parse("quadrantChart\n  x-axis Effort\n  y-axis Low --> High\n  quadrant-1 A\n");
        configure(&mut quadrant, "config:\n  quadrantChart:\n    chartWidth: 600\n    chartHeight: 400\n    xAxisPosition: top\n    yAxisPosition: right\n");
        assert_eq!((quadrant.size, quadrant.x_top, quadrant.y_right), (Some((540., 340.)), true, true));
        let elements = elements(&quadrant, Style::default(), measure);
        let find = |id: &str| elements.iter().find(|element| element.id == id).unwrap();
        let grid = find("quadrant-2").bounds().union(find("quadrant-4").bounds());
        assert!((grid.w - 540.).abs() < 0.5 && (grid.h - 340.).abs() < 0.5);
        // 横轴的字在上面，竖轴的字在右边
        assert!(find("x-axis-low").center().y < grid.y && find("y-axis-high").center().x > grid.right());
    }
}
