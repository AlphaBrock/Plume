//! 导入 Mermaid 图表（移植自 LogeaseTools 白板插件）。
//! 流程图、状态图、类图由 Plume 正文同一个引擎 `mermaid-svg` 解析，转成画布上能继续编辑的图形：
//! 节点是带文字的形状，连线连在节点上，子图、命名空间、复合状态是画框；位置由 flow.rs 按白板的字号重新排。
//! 类图的类是分了栏的框，状态图的起点、终点、分叉、选择按 Mermaid 的样子画。
//! ER 图（er.rs）、时序图（sequence.rs）、甘特图（gantt.rs）、象限图（quadrant.rs）、时间线（timeline.rs）
//! 自己解析和排版。其他类型的图（饼图、思维导图等）用 `mermaid-svg` 画成一张矢量图放进来。

mod draw;
pub mod er;
pub mod flow;
pub mod gantt;
pub mod quadrant;
mod read;
pub mod sequence;
mod style;
mod text;
pub mod timeline;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use crate::whiteboard::core::layout::Measure;
use crate::whiteboard::core::model::{Element, Form, Head, Kind, Picture, Style, vec2};
use crate::whiteboard::render::picture::SVG_MIME;

use draw::elements;
#[cfg(test)]
use draw::{EDGE_LABEL_RATIO, NODE_FONT_SIZE, NOTE_FILL};
use read::{from_class, from_flowchart, from_state};
pub(crate) use draw::label_shape;
pub(crate) use style::{NodeStyle, Styles, apply_style};
#[cfg(test)]
use text::{entities, generics, plain};
pub(crate) use text::{setting, split_config};

// ---- 中间图：引擎无关的节点、连线、画框 ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GraphKind {
    Flowchart,
    State,
    Class,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Rect,
    /// 圆角矩形（流程图的圆角、体育场形，状态图的状态）
    Round,
    Diamond,
    Circle,
    /// 基本形状之外的：数据库圆柱、六边形、平行四边形、双边框
    Special(Form),
    /// 状态图的分叉、汇合
    ForkJoin,
    /// 状态图的起点、终点、选择
    Start,
    End,
    Choice,
}

#[derive(Clone, Debug)]
struct Node {
    id: String,
    shape: Shape,
    /// 写的字，换行已经换成 \n；公式还是 `$…$` 的样子
    label: String,
    /// 分了栏的框：标题几行、下面每栏几行（类图的类）
    sections: Option<(Vec<String>, Vec<Vec<String>>)>,
    style: NodeStyle,
}

#[derive(Clone, Debug, Default)]
struct Edge {
    from: String,
    to: String,
    label: Option<String>,
    /// 类图关系两头的数量
    start_label: Option<String>,
    end_label: Option<String>,
    start_head: Option<Head>,
    end_head: Option<Head>,
    dashed: bool,
    thick: bool,
    /// `~~~`：只管排版，不画
    invisible: bool,
    stroke: Option<String>,
    stroke_width: Option<f32>,
    label_color: Option<String>,
}

#[derive(Clone, Debug)]
struct Group {
    id: String,
    label: String,
    /// 包含的全部节点（连同里层画框里的）
    nodes: Vec<String>,
    /// 流程图的子图里写的 direction
    direction: Option<flow::Direction>,
    style: NodeStyle,
    /// 状态图里并行的几块：排版时各自聚在一起，但不画框
    frame: bool,
}

#[derive(Clone, Debug)]
struct Graph {
    kind: GraphKind,
    direction: flow::Direction,
    /// 按图里写的先后
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    groups: Vec<Group>,
    /// 类图的注释：说的是哪个类（单独一个的没有）、写的字
    class_notes: Vec<(Option<String>, String)>,
    /// 状态图的注释：说的是哪个状态、写的字、写在左边
    state_notes: Vec<(String, String, bool)>,
}

// ---- 读图 ----

/// 不用 `mermaid-svg`、自己解析和排版的图。
enum Own {
    Er(er::Er),
    Sequence(sequence::Sequence),
    Gantt(gantt::Gantt),
    Quadrant(quadrant::Quadrant),
    Timeline(timeline::Timeline),
}

impl Own {
    /// 读出东西来才算这种图，写了个开头的交给 `mermaid-svg` 去报错
    fn read(source: &str) -> Option<Own> {
        // 配置（front matter、%%{init}%%，可以写成好几行）不是正文，要用的图自己从配置里读
        let (body, config) = split_config(source);
        let own = if er::is_er(&body) {
            Own::Er(er::parse(&body))
        } else if sequence::is_sequence(&body) {
            Own::Sequence(sequence::parse(&body))
        } else if gantt::is_gantt(&body) {
            let mut gantt = gantt::parse(&body);
            gantt::configure(&mut gantt, &config);
            Own::Gantt(gantt)
        } else if quadrant::is_quadrant(&body) {
            let mut quadrant = quadrant::parse(&body);
            quadrant::configure(&mut quadrant, &config);
            Own::Quadrant(quadrant)
        } else if timeline::is_timeline(&body) {
            Own::Timeline(timeline::parse(source))
        } else {
            return None;
        };
        let filled = match &own {
            Own::Er(er) => !er.entities.is_empty(),
            Own::Sequence(sequence) => !sequence.participants.is_empty(),
            Own::Gantt(gantt) => !gantt.tasks.is_empty(),
            // 象限图只写了轴和象限也画得出来
            Own::Quadrant(quadrant) => {
                quadrant.names.iter().any(|name| !name.is_empty()) || !quadrant.points.is_empty() || !quadrant.x_axis.0.is_empty()
            }
            Own::Timeline(timeline) => !timeline.periods.is_empty() || !timeline.sections.is_empty(),
        };
        filled.then_some(own)
    }

    fn elements(&self, style: Style, measure: Measure) -> Vec<Element> {
        match self {
            Own::Er(er) => er::elements(er, style, measure),
            Own::Sequence(sequence) => sequence::elements(sequence, style, measure),
            Own::Gantt(gantt) => gantt::elements(gantt, style, measure),
            Own::Quadrant(quadrant) => quadrant::elements(quadrant, style, measure),
            Own::Timeline(timeline) => timeline::elements(timeline, style, measure),
        }
    }
}

/// 读好的一张图。
pub struct Diagram {
    /// 转不成图形的图画成的 SVG
    svg: String,
    width: f32,
    height: f32,
    graph: Option<Graph>,
    own: Option<Own>,
}

impl Diagram {
    /// 能不能转成可以编辑的图形。
    #[cfg(test)]
    pub fn editable(&self) -> bool {
        self.own.is_some() || self.graph.as_ref().is_some_and(|graph| !graph.nodes.is_empty())
    }

    /// 放进画布的元素：能编辑的图是一组图形，其他图是一张矢量图。
    pub fn to_elements(&self, style: Style, measure: Measure) -> Vec<Element> {
        match (&self.own, &self.graph) {
            (Some(own), _) => own.elements(style, measure),
            (None, Some(graph)) if !graph.nodes.is_empty() => elements(graph, style, measure),
            _ if self.svg.is_empty() => Vec::new(),
            _ => vec![picture_element(self)],
        }
    }
}

/// SVG 根元素上写的宽或高。
fn svg_size(svg: &str, name: &str) -> Option<f32> {
    let start = svg.find("<svg")?;
    let tag = &svg[start..start + svg[start..].find('>')?];
    let needle = format!(" {name}=\"");
    let at = tag.find(&needle)? + needle.len();
    tag[at..at + tag[at..].find('"')?].trim_end_matches("px").parse().ok()
}

/// 一张图最长多少个画布单位
const MAX_DIAGRAM_LENGTH: f32 = 1e6;

/// 把读好的图排成画布元素。排版遇到没料到的图可能 panic，接住当作画不出来，不能带着整个程序退出。
pub fn lay_out(diagram: &Diagram, style: Style) -> Result<Vec<Element>, String> {
    let failed = || "failed to lay out Mermaid diagram".to_string();
    let elements = catch_unwind(AssertUnwindSafe(|| diagram.to_elements(style, crate::whiteboard::render::measure)))
        .map_err(|_| failed())?;
    // 日期写错时甘特图会宽得离谱，这样的图画出来也没法看
    let sane = |element: &Element| {
        [element.x, element.y, element.width, element.height].iter().all(|length| length.abs() <= MAX_DIAGRAM_LENGTH)
    };
    if elements.iter().all(sane) { Ok(elements) } else { Err(failed()) }
}

/// 文件里读出来的 Mermaid（.mmd 之类）排成画布元素。读不出来是 None。
pub fn import(source: &str, style: Style) -> Option<Vec<Element>> {
    let elements = lay_out(&render(source).ok()?, style).ok()?;
    (!elements.is_empty()).then_some(elements)
}

/// 读一张图。写错的地方返回错误说明；解析器遇到没见过的写法可能直接 panic，这里一并接住。
pub fn render(source: &str) -> Result<Diagram, String> {
    let source = source.to_string();
    let read = catch_unwind(AssertUnwindSafe(move || {
        let empty = |own| Diagram { svg: String::new(), width: 0., height: 0., graph: None, own };
        if let Some(own) = Own::read(&source) {
            return Ok(empty(Some(own)));
        }
        let parsed = mermaid_svg::parse(source.trim()).map_err(|error| error.to_string())?;
        let graph = match &parsed {
            mermaid_svg::Diagram::Flowchart(d) => Some(from_flowchart(d)),
            mermaid_svg::Diagram::State(d) => Some(from_state(d)),
            mermaid_svg::Diagram::Class(d) => Some(from_class(d)),
            _ => None,
        };
        if graph.as_ref().is_some_and(|graph| !graph.nodes.is_empty()) {
            return Ok(Diagram { graph, ..empty(None) });
        }
        // 转不成图形的图：用正文同一个引擎画成矢量图，字体和正文一致
        let mut theme = mermaid_svg::Theme::default_theme();
        theme.font_family = std::borrow::Cow::Borrowed(crate::platform::UI_FONT);
        theme.responsive = false;
        let svg = mermaid_svg::render_diagram_with(&parsed, &theme).map_err(|error| error.to_string())?;
        let (width, height) = (svg_size(&svg, "width").unwrap_or(400.), svg_size(&svg, "height").unwrap_or(300.));
        Ok(Diagram { svg, width, height, graph, own: None })
    }));
    read.unwrap_or_else(|_| Err("this diagram could not be read".into()))
}

/// 整张图作为一个图片元素。
fn picture_element(diagram: &Diagram) -> Element {
    let mut hasher = DefaultHasher::new();
    diagram.svg.hash(&mut hasher);
    let id = format!("mermaid-{:016x}", hasher.finish());
    let mut element = Element::new(Kind::Image, id.clone(), 1, Style::default(), vec2(0., 0.));
    (element.width, element.height) = (diagram.width.max(1.), diagram.height.max(1.));
    element.picture = Some(Picture {
        id,
        mime: SVG_MIME.into(),
        data: Arc::new(diagram.svg.clone().into_bytes()),
    });
    element
}

#[cfg(test)]
mod tests;
