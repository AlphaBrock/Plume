//! Mermaid 的样式：`classDef`、`style`、`linkStyle` 和主题变量，算出每个节点、连线的颜色线宽。

use std::collections::HashMap;

use crate::whiteboard::core::model::{Color, Element, FillStyle, StrokeStyle};

// ---- 样式 ----

/// classDef、style 里写的颜色、线宽、虚线、字色。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct NodeStyle {
    pub fill: Option<String>,
    pub stroke: Option<String>,
    pub stroke_width: Option<f32>,
    pub stroke_dasharray: Option<String>,
    pub text_color: Option<String>,
}

impl NodeStyle {
    /// 一条样式（键、值）写进来：写了的项盖住原来的，没写的不动。
    fn set(&mut self, key: &str, value: &str) {
        let value = value.trim().trim_end_matches(';').trim().trim_end_matches("!important").trim();
        if value.is_empty() {
            return;
        }
        match key.trim() {
            "fill" => self.fill = Some(value.to_string()),
            "stroke" => self.stroke = Some(value.to_string()),
            "stroke-width" => self.stroke_width = value.trim_end_matches("px").trim().parse().ok().or(self.stroke_width),
            "stroke-dasharray" => self.stroke_dasharray = Some(value.to_string()),
            "color" => self.text_color = Some(value.to_string()),
            _ => {}
        }
    }

    /// `mermaid-svg` 解析出的一组样式依次叠上来。
    pub(super) fn extend(&mut self, pairs: &[(String, String)]) {
        for (key, value) in pairs {
            self.set(key, value);
        }
    }
}

/// classDef 默认样式、分给它的样式类、直接写的 style 依次叠成一个节点的样式。
pub(super) fn resolve_style(defs: &HashMap<String, Vec<(String, String)>>, classes: &[String], direct: &[(String, String)]) -> NodeStyle {
    let mut style = NodeStyle::default();
    for class in std::iter::once("default").chain(classes.iter().map(String::as_str)) {
        if let Some(pairs) = defs.get(class) {
            style.extend(pairs);
        }
    }
    style.extend(direct);
    style
}

/// classDef 和 style 里写的颜色、线宽、虚线。
pub(crate) fn apply_style(element: &mut Element, source: &NodeStyle) {
    let color = |value: &Option<String>| value.as_deref().and_then(|value| Color::parse(value.trim()));
    if let Some(fill) = color(&source.fill) {
        element.style.background = Some(fill);
        element.style.fill = FillStyle::Solid;
    }
    if let Some(stroke) = color(&source.stroke) {
        element.style.stroke = stroke;
    }
    if let Some(width) = source.stroke_width {
        element.style.stroke_width = width.clamp(0.5, 8.);
    }
    if source.stroke_dasharray.as_deref().is_some_and(|dash| !dash.trim().is_empty() && dash.trim() != "0") {
        element.style.stroke_style = StrokeStyle::Dashed;
    }
    element.text_color = color(&source.text_color).filter(|text| *text != element.style.stroke);
}

/// style、classDef 写的一串样式（fill:#f9f,stroke:#333,stroke-width:2px,color:#000,stroke-dasharray: 5 5）。
fn add_style(style: &mut NodeStyle, spec: &str) {
    for part in spec.split(',') {
        if let Some((key, value)) = part.split_once(':') {
            style.set(key, value);
        }
    }
}

/// 逗号分开的几个名字。
fn names(list: &str) -> Vec<String> {
    list.split(',').map(|name| name.trim().trim_matches('"').to_string()).filter(|name| !name.is_empty()).collect()
}

/// ER 图里写的样式：classDef 定义的样式类，分给节点的样式类（class A,B 名字、cssClass "A,B" 名字、
/// 节点后面的 :::名字），style 直接写给节点的。ER 图是自己解析的，在这里读。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Styles {
    /// 样式类的名字、写的样式
    classes: Vec<(String, String)>,
    /// 节点、分给它的样式类
    assigned: Vec<(String, String)>,
    /// 节点、直接写给它的样式
    direct: Vec<(String, String)>,
}

impl Styles {
    /// 是样式语句就记下来，返回 true（写了一半的也算，不再当成别的）。
    /// `class A,B 名字` 只在 ER 图里是分样式类，类图里 class 是声明一个类。
    pub(crate) fn read(&mut self, line: &str, class_assigns: bool) -> bool {
        let line = line.trim();
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let (first, second) = rest.split_once(char::is_whitespace).map_or((rest, ""), |(first, second)| (first, second.trim()));
        match word.to_ascii_lowercase().as_str() {
            "style" => {
                for id in names(first) {
                    self.direct.push((id, second.to_string()));
                }
            }
            "classdef" => {
                for name in names(first) {
                    self.classes.push((name, second.to_string()));
                }
            }
            "cssclass" => {
                // cssClass "A,B" 名字
                let (ids, class) = rest.strip_prefix('"').and_then(|rest| rest.split_once('"')).unwrap_or((first, second));
                for id in names(ids) {
                    self.assign(&id, class);
                }
            }
            "class" if class_assigns => {
                for id in names(first) {
                    self.assign(&id, second);
                }
            }
            _ => return false,
        }
        true
    }

    /// 把样式类分给一个节点。
    pub(crate) fn assign(&mut self, id: &str, class: &str) {
        let class = class.trim();
        if !id.is_empty() && !class.is_empty() {
            self.assigned.push((id.to_string(), class.to_string()));
        }
    }

    /// 一个节点最后的样式：在 base 上依次叠 classDef default、分给它的样式类、style 写的。都没写时是 None。
    pub(crate) fn of(&self, id: &str, base: &NodeStyle) -> Option<NodeStyle> {
        let mut classes = vec!["default"];
        classes.extend(self.assigned.iter().filter(|(node, _)| node == id).map(|(_, class)| class.as_str()));
        let mut specs: Vec<&str> = classes
            .iter()
            .flat_map(|class| self.classes.iter().filter(move |(name, _)| name == class).map(|(_, spec)| spec.as_str()))
            .collect();
        specs.extend(self.direct.iter().filter(|(node, _)| node == id).map(|(_, spec)| spec.as_str()));
        if specs.is_empty() {
            return None;
        }
        let mut style = base.clone();
        for spec in specs {
            add_style(&mut style, spec);
        }
        Some(style)
    }
}
