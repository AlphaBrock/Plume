//! 读写 Excalidraw 的 JSON 格式（.excalidraw 文件和剪贴板）。
//! 只是按公开的格式互通数据，没有用到 Excalidraw 的代码。不支持的元素类型读入时跳过。
//!
//! 和 Excalidraw 不完全对应的地方：
//! - 形状里的文字在文件里是一个单独的文字元素，用 containerId 指向形状，读入时合并回去。
//! - 便签在文件里是一个实心矩形加里面的文字，customData 里做了标记，读入时认回来。
//! - 评论在文件里是一个实心的小圆，内容和日期都在 customData 里。
//!
//! 也读得懂 Excalidraw 的简写格式（见 shorthand.rs），保存时写成标准格式。

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::whiteboard::core::elbow;
use crate::whiteboard::core::layout::{self, Measure};
use crate::whiteboard::core::model::{
    Align, ArrowKind, Bind, COMMENT_COLOR, Color, Element, FillStyle, Font, Head, Kept, Kind, Picture, Rect, Reply, STICKY_COLOR, StrokeStyle, Style, Vec2, vec2,
};
use crate::whiteboard::render::{self, picture};
use crate::whiteboard::core::route;

use super::shorthand;

const FILE_TYPE: &str = "excalidraw";
const CLIPBOARD_TYPE: &str = "excalidraw/clipboard";
const FORMAT_VERSION: u32 = 2;
const SOURCE: &str = "Plume";
/// Excalidraw 的字体编号：5 是它的手写体，2 是常规的无衬线体；1 是它旧版的手写体
const FONT_HAND: u64 = 5;
const FONT_NORMAL: u64 = 2;
const FONT_HAND_LEGACY: u64 = 1;
const LINE_HEIGHT: f32 = 1.25;
/// 圆角类型：2 用于线条和菱形，3 用于矩形
const ROUND_PROPORTIONAL: u32 = 2;
const ROUND_ADAPTIVE: u32 = 3;
const STICKY_MARK: &str = "logeaseSticky";
const STICKY_TEXT_COLOR: &str = "textColor";
const COMMENT_MARK: &str = "logeaseComment";
const COMMENT_TEXT: &str = "text";
const COMMENT_REPLIES: &str = "replies";
const COMMENT_RESOLVED: &str = "resolved";
/// 评论贴在哪个元素上：{ id, x, y }，x、y 是元素里的比例。评论自己的坐标照写，不认识这一项的程序打开时位置也对
const COMMENT_ON: &str = "on";
const DATE: &str = "date";
/// 画框的填充方式是 0.3.0 才有的，之前的版本不管文件里写的什么都画成实心。
/// 有这个标记才按文件里的填充方式来，旧文件打开还是原来的样子
const FRAME_FILL_MARK: &str = "logeaseFill";
const LABEL_SUFFIX: &str = "-label";

/// 往返保留的不认识元素、其引用的原始 files 条目及原始 appState，避免打开再保存时丢数据。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneExtras {
    pub passthrough: Vec<Value>,
    pub passthrough_files: Map<String, Value>,
    pub app_state: Option<Value>,
}

/// Plume 不改、只负责原样带回去的元素属性（裁剪和翻转会照着画，但不能改）
const KEPT_FIELDS: [&str; 6] = ["link", "crop", "scale", "pressures", "simulatePressure", "polygon"];
/// 文字靠哪边在文件里的写法
const ALIGNS: [(Align, &str); 3] = [(Align::Start, "left"), (Align::Center, "center"), (Align::End, "right")];
const VERTICAL_ALIGNS: [(Align, &str); 3] = [(Align::Start, "top"), (Align::Center, "middle"), (Align::End, "bottom")];

fn align_name(names: [(Align, &'static str); 3], align: Align) -> &'static str {
    names.into_iter().find(|(known, _)| *known == align).map_or("", |(_, name)| name)
}

/// 和平时一样时是 None。
fn align_from(names: [(Align, &str); 3], name: Option<&str>, usual: Align) -> Option<Align> {
    names.into_iter().find(|(_, known)| Some(*known) == name).map(|(align, _)| align).filter(|align| *align != usual)
}

/// 读入时挑出要原样带回去的属性。customData 里别的工具写的内容也算
fn kept_fields(item: &Map<String, Value>) -> Map<String, Value> {
    let mut kept: Map<String, Value> = KEPT_FIELDS
        .iter()
        .filter_map(|name| Some((name.to_string(), item.get(*name)?.clone())))
        .filter(|(_, value)| !value.is_null() && *value != json!(false))
        .collect();
    // 和我们自己会写的一样的不用记
    if kept.get("scale") == Some(&json!([1, 1])) {
        kept.remove("scale");
    }
    if kept.get("simulatePressure") == Some(&json!(true)) && kept.get("pressures").is_none_or(|pressures| *pressures == json!([])) {
        kept.remove("simulatePressure");
        kept.remove("pressures");
    }
    if let Some(custom) = item.get("customData").and_then(Value::as_object) {
        let ours = [STICKY_MARK, STICKY_TEXT_COLOR, COMMENT_MARK, COMMENT_TEXT, COMMENT_REPLIES, COMMENT_RESOLVED, COMMENT_ON, DATE, FRAME_FILL_MARK];
        let marked = [STICKY_MARK, COMMENT_MARK, FRAME_FILL_MARK].iter().any(|mark| custom.contains_key(*mark));
        // 没有我们的标记时，同名的键也是别人的
        let foreign: Map<String, Value> = custom
            .iter()
            .filter(|(key, _)| !marked || !ours.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if !foreign.is_empty() {
            kept.insert("customData".into(), foreign.into());
        }
    }
    // 认不出的字体和填充方式按最接近的画，原来写的是什么记下来
    if let Some(number) = item.get("fontFamily").filter(|number| !matches!(number.as_u64(), Some(FONT_HAND | FONT_HAND_LEGACY | FONT_NORMAL) | None)) {
        kept.insert("fontFamily".into(), number.clone());
    }
    if let Some(name) = item.get("fillStyle").filter(|name| !matches!(name.as_str(), Some("hachure" | "cross-hatch" | "solid") | None)) {
        kept.insert("fillStyle".into(), name.clone());
    }
    if kept.contains_key("pressures") {
        // false 在上面当成默认值滤掉了，但有压力数据时它说明压力是真的
        kept.insert("simulatePressure".into(), item.get("simulatePressure").cloned().unwrap_or(json!(false)));
    }
    kept
}

/// 保存时把 `kept_fields` 挑出来的属性放回去
fn restore_kept(item: &mut Map<String, Value>, kept: &Map<String, Value>) {
    // 笔迹改过点数以后，原来的压力就对不上了
    let count = |fields: &Map<String, Value>, name: &str| fields.get(name).and_then(Value::as_array).map(Vec::len);
    let pressures_fit = count(kept, "pressures").is_some_and(|n| n == 0 || Some(n) == count(item, "points"));
    for (name, value) in kept {
        match name.as_str() {
            "pressures" | "simulatePressure" if !pressures_fit => {}
            // 在 Plume 里换过字体、填充方式的，以换过的为准
            "fontFamily" if item.get(name) != Some(&json!(FONT_NORMAL)) => {}
            "fillStyle" if item.get(name) != Some(&json!("hachure")) => {}
            "customData" => match item.get_mut("customData").and_then(Value::as_object_mut) {
                Some(ours) => {
                    for (key, value) in value.as_object().into_iter().flatten() {
                        ours.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                }
                None => {
                    item.insert(name.clone(), value.clone());
                }
            },
            _ => {
                item.insert(name.clone(), value.clone());
            }
        }
    }
}

/// 形状里能写字的地方（左上角和宽高），和 Excalidraw 的算法一样：椭圆和菱形取里面最大的那块矩形，四周再留边。
fn label_room(shape: &Map<String, Value>) -> Option<[f64; 4]> {
    const PADDING: f64 = 5.;
    let get = |name: &str| shape.get(name)?.as_f64();
    let (x, y, w, h) = (get("x")?, get("y")?, get("width")?, get("height")?);
    let inset = match shape.get("type")?.as_str()? {
        "rectangle" => 0.,
        "ellipse" => (1. - std::f64::consts::FRAC_1_SQRT_2) / 2.,
        "diamond" => 0.25,
        _ => return None,
    };
    Some([x + w * inset + PADDING, y + h * inset + PADDING, w * (1. - 2. * inset) - PADDING * 2., h * (1. - 2. * inset) - PADDING * 2.])
}

/// 形状里靠边的字，Excalidraw 离边比我们近一些，存的时候按它的位置写。
fn align_label(label: &mut Map<String, Value>, [x, y, w, h]: [f64; 4]) {
    let size = |label: &Map<String, Value>, name: &str| label.get(name).and_then(Value::as_f64).unwrap_or(0.);
    let left = match label.get("textAlign").and_then(Value::as_str) {
        Some("left") => Some(x),
        Some("right") => Some(x + w - size(label, "width")),
        _ => None,
    };
    let top = match label.get("verticalAlign").and_then(Value::as_str) {
        Some("top") => Some(y),
        Some("bottom") => Some(y + h - size(label, "height")),
        _ => None,
    };
    if let Some(left) = left {
        label.insert("x".into(), json!(left));
    }
    if let Some(top) = top {
        label.insert("y".into(), json!(top));
    }
}

#[derive(Debug, PartialEq)]
pub struct Loaded {
    pub elements: Vec<Element>,
    /// 嵌入网页等不支持的元素个数
    pub skipped: usize,
    /// 原样透传的未知元素、关联文件与 appState
    pub extras: SceneExtras,
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Rectangle | Kind::Sticky => "rectangle",
        Kind::Diamond => "diamond",
        Kind::Ellipse | Kind::Comment => "ellipse",
        Kind::Line => "line",
        Kind::Arrow => "arrow",
        Kind::Draw => "freedraw",
        Kind::Text => "text",
        Kind::Frame => "frame",
        Kind::Image => "image",
    }
}

fn kind_from(name: &str) -> Option<Kind> {
    Some(match name {
        "rectangle" => Kind::Rectangle,
        "diamond" => Kind::Diamond,
        "ellipse" => Kind::Ellipse,
        "line" => Kind::Line,
        "arrow" => Kind::Arrow,
        "freedraw" => Kind::Draw,
        "text" => Kind::Text,
        "frame" | "magicframe" => Kind::Frame,
        "image" => Kind::Image,
        _ => return None,
    })
}

fn label_id(element: &Element) -> String {
    format!("{}{LABEL_SUFFIX}", element.id)
}

/// 每种元素都有的字段。
fn common(element: &Element, id: &str, kind: &str) -> Value {
    let style = &element.style;
    json!({
        "id": id,
        "type": kind,
        "x": element.x,
        "y": element.y,
        "width": element.width,
        "height": element.height,
        "angle": element.angle,
        "strokeColor": style.stroke.hex(),
        "backgroundColor": style.background.map_or("transparent".to_string(), Color::hex),
        "fillStyle": match style.fill {
            FillStyle::Hachure => "hachure",
            FillStyle::CrossHatch => "cross-hatch",
            FillStyle::Solid => "solid",
        },
        "strokeWidth": style.stroke_width,
        "strokeStyle": match style.stroke_style {
            StrokeStyle::Solid => "solid",
            StrokeStyle::Dashed => "dashed",
            StrokeStyle::Dotted => "dotted",
        },
        "roughness": style.roughness,
        "opacity": style.opacity,
        "roundness": null,
        "seed": element.seed,
        "version": 1,
        "versionNonce": element.seed,
        "isDeleted": false,
        "groupIds": element.groups,
        "frameId": element.frame,
        "boundElements": null,
        "updated": 1,
        "link": null,
        "locked": element.locked,
    })
}

fn text_fields(fields: &mut Map<String, Value>, text: &str, original: &str, font_size: f32, (align, vertical): (Align, Align)) {
    // 字体编号由 element_values 和 label_value 写
    fields.insert("text".into(), json!(text));
    fields.insert("originalText".into(), json!(original));
    fields.insert("fontSize".into(), json!(font_size));
    fields.insert("textAlign".into(), json!(align_name(ALIGNS, align)));
    fields.insert("verticalAlign".into(), json!(align_name(VERTICAL_ALIGNS, vertical)));
    fields.insert("autoResize".into(), json!(true));
    fields.insert("lineHeight".into(), json!(LINE_HEIGHT));
}

/// 形状里的文字：Excalidraw 里它是一个绑在形状上的文字元素，位置按我们排好的版写。
fn font_number(font: Font) -> u64 {
    match font {
        Font::Hand => FONT_HAND,
        Font::Normal => FONT_NORMAL,
    }
}

fn label_value(element: &Element, measure: Measure) -> Value {
    let layout = layout::layout(element, measure);
    let lines: Vec<&str> = layout.lines.iter().map(|line| element.text[line.range.clone()].trim_end()).collect();
    let width = lines.iter().map(|line| measure(line, layout.font_size, layout.font).0).fold(0., f32::max);
    let top = layout.lines.first().map_or(0., |line| line.origin.y);
    let mut value = common(element, &label_id(element), "text");
    let fields = value.as_object_mut().expect("json! built an object");
    // 每行都居中，最左边那行的起点就是整段的左边；形状里的和连线上的文字一样算
    let left = layout.lines.iter().map(|line| line.origin.x).fold(f32::MAX, f32::min);
    fields.insert("x".into(), json!(element.x + left));
    fields.insert("y".into(), json!(element.y + top));
    fields.insert("width".into(), json!(width));
    fields.insert("height".into(), json!(layout.height()));
    fields.insert("backgroundColor".into(), json!("transparent"));
    fields.insert("strokeColor".into(), json!(layout.color.hex()));
    fields.insert("containerId".into(), json!(element.id));
    // 字在线上走到多远的地方，0.5 是线长的一半。Excalidraw 不写这一项时放在中间那个点（或中间那段的中点），
    // 拐角多的折线两边会对不上
    if element.kind.is_linear() {
        fields.insert("labelPosition".into(), json!(element.label_at));
    }
    fields.insert("fontFamily".into(), json!(font_number(layout.font)));
    // 连线上的字总是居中
    let style = &element.style;
    let aligns = if element.kind.is_linear() {
        (Align::Center, Align::Center)
    } else {
        (style.align_in(element.kind), style.vertical_align.unwrap_or(Align::Center))
    };
    text_fields(fields, &lines.join("\n"), &element.text, layout.font_size, aligns);
    value
}

fn bind_value(bind: &Option<Bind>) -> Value {
    match bind {
        Some(bind) => json!({
            "elementId": bind.id,
            "focus": 0,
            "gap": 0,
            "fixedPoint": [bind.ratio.x, bind.ratio.y],
        }),
        None => Value::Null,
    }
}

/// 一个元素在文件里对应的条目：自己，加上里面的文字。bound 是连在它上面的连线。
fn element_values(element: &Element, bound: &[&str], measure: Measure, values: &mut Vec<Value>) {
    let style = &element.style;
    let mut value = common(element, &element.id, kind_name(element.kind));
    let fields = value.as_object_mut().expect("json! built an object");
    let labelled = (element.kind.is_container() || element.kind.is_linear()) && !element.text.is_empty();
    // 形状还没写字时也记下字体，再打开时不会变
    fields.insert("fontFamily".into(), json!(font_number(style.font)));
    let mut attached: Vec<Value> = Vec::new();
    if labelled {
        attached.push(json!({ "type": "text", "id": label_id(element) }));
    }
    attached.extend(bound.iter().map(|id| json!({ "type": "arrow", "id": id })));
    if !attached.is_empty() {
        fields.insert("boundElements".into(), attached.into());
    }
    match (style.round, element.kind) {
        (true, Kind::Rectangle) => fields.insert("roundness".into(), json!({ "type": ROUND_ADAPTIVE })),
        (true, Kind::Diamond) => fields.insert("roundness".into(), json!({ "type": ROUND_PROPORTIONAL })),
        _ => None,
    };
    if element.kind.has_points() {
        let points: Vec<Value> = element.points.iter().map(|point| json!([point.x, point.y])).collect();
        fields.insert("points".into(), points.into());
    }
    match element.kind {
        Kind::Line | Kind::Arrow => {
            let head = |head: Option<Head>| head.map_or(Value::Null, |head| json!(head.name()));
            fields.insert("startArrowhead".into(), head(element.start_head));
            fields.insert("endArrowhead".into(), head(element.end_head));
            fields.insert("startBinding".into(), bind_value(&element.start_bind));
            fields.insert("endBinding".into(), bind_value(&element.end_bind));
            fields.insert("lastCommittedPoint".into(), Value::Null);
            match style.arrow {
                ArrowKind::Straight => {}
                ArrowKind::Curve => {
                    fields.insert("roundness".into(), json!({ "type": ROUND_PROPORTIONAL }));
                }
                ArrowKind::Elbow => {
                    fields.insert("elbowed".into(), json!(true));
                    // 手动固定的段：index 是这段终点的序号，start、end 是两头（相对第一个点），和 Excalidraw 一样
                    let fixed: Vec<Value> = element
                        .fixed
                        .iter()
                        .filter_map(|index| {
                            let (start, end) = (element.points.get(*index)?, element.points.get(index + 1)?);
                            Some(json!({ "index": index + 1, "start": [start.x, start.y], "end": [end.x, end.y] }))
                        })
                        .collect();
                    fields.insert("fixedSegments".into(), if fixed.is_empty() { Value::Null } else { fixed.into() });
                    for name in ["startIsSpecial", "endIsSpecial"] {
                        fields.insert(name.into(), Value::Null);
                    }
                }
            }
        }
        Kind::Draw => {
            fields.insert("pressures".into(), json!([]));
            fields.insert("simulatePressure".into(), json!(true));
            fields.insert("lastCommittedPoint".into(), Value::Null);
        }
        Kind::Text => {
            text_fields(fields, &element.text, &element.text, style.font_size, (style.align_in(Kind::Text), Align::Start));
            fields.insert("containerId".into(), Value::Null);
        }
        Kind::Frame => {
            fields.insert("name".into(), if element.text.is_empty() { Value::Null } else { json!(element.text) });
            fields.insert("customData".into(), json!({ FRAME_FILL_MARK: true }));
        }
        Kind::Sticky => {
            // 在 Excalidraw 里看起来是一张没有边线的实心卡片
            let background = style.background.unwrap_or(STICKY_COLOR);
            fields.insert("backgroundColor".into(), json!(background.hex()));
            fields.insert("fillStyle".into(), json!("solid"));
            fields.insert("strokeColor".into(), json!("transparent"));
            let mut custom = json!({ STICKY_MARK: true, STICKY_TEXT_COLOR: style.stroke.hex() });
            if !element.date.is_empty() {
                custom[DATE] = json!(element.date);
            }
            fields.insert("customData".into(), custom);
        }
        Kind::Comment => {
            // 在 Excalidraw 里看起来是一个实心的小圆点，内容留在 customData 里不丢
            fields.insert("backgroundColor".into(), json!(style.background.unwrap_or(COMMENT_COLOR).hex()));
            fields.insert("fillStyle".into(), json!("solid"));
            fields.insert("strokeColor".into(), json!("transparent"));
            let mut custom = json!({
                COMMENT_MARK: true,
                COMMENT_TEXT: element.text,
                DATE: element.date,
                COMMENT_REPLIES: element.replies.iter().map(|reply| json!({ COMMENT_TEXT: reply.text, DATE: reply.date })).collect::<Vec<_>>(),
                COMMENT_RESOLVED: element.resolved,
            });
            if let Some(on) = &element.on {
                custom[COMMENT_ON] = json!({ "id": on.id, "x": on.ratio.x, "y": on.ratio.y });
            }
            fields.insert("customData".into(), custom);
        }
        Kind::Image => {
            fields.insert("fileId".into(), json!(element.picture.as_ref().map(|picture| &picture.id)));
            fields.insert("status".into(), json!("saved"));
            fields.insert("scale".into(), json!([1, 1]));
            fields.insert("crop".into(), Value::Null);
        }
        _ => {}
    }
    let kept = element.kept.as_deref();
    if let Some(kept) = kept {
        restore_kept(fields, &kept.own);
    }
    let room = label_room(fields);
    values.push(value);
    if labelled {
        let mut label = label_value(element, measure);
        let fields = label.as_object_mut().expect("json! built an object");
        if let Some(kept) = kept {
            restore_kept(fields, &kept.label);
        }
        if let Some(room) = room {
            align_label(fields, room);
        }
        values.push(label);
    }
}

/// 坐标和尺寸最大取到多少：再大就不是正常的画布了，照着去画会占满内存
const MAX_LENGTH: f64 = 1e7;
const MAX_STROKE_WIDTH: f32 = 1000.;
const MAX_FONT_SIZE: f32 = 2000.;

fn length(value: &Value) -> Option<f32> {
    Some(value.as_f64()?.clamp(-MAX_LENGTH, MAX_LENGTH) as f32)
}

fn number(fields: &Map<String, Value>, name: &str) -> Option<f32> {
    length(fields.get(name)?)
}

fn text<'a>(fields: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    fields.get(name)?.as_str()
}

fn point(value: &Value) -> Option<Vec2> {
    let pair = value.as_array()?;
    Some(vec2(length(pair.first()?)?, length(pair.get(1)?)?))
}

/// 读入时一个条目的内容。
#[derive(Clone)]
struct Parsed {
    element: Element,
    /// 文字元素绑在哪个形状上
    container: Option<String>,
    /// 连线上的文字在线上走到多远的地方
    label_at: Option<f32>,
    /// 写在形状里时文字横着、竖着靠哪边
    aligns: (Option<Align>, Option<Align>),
    /// 连线两端的连接点，文件里没写位置时读入后再算
    exact: [bool; 2],
}

fn bind_from(fields: &Map<String, Value>, name: &str) -> (Option<Bind>, bool) {
    let Some(binding) = fields.get(name).and_then(Value::as_object) else {
        return (None, false);
    };
    let Some(id) = text(binding, "elementId") else {
        return (None, false);
    };
    let ratio = binding.get("fixedPoint").and_then(point);
    let bind = Bind {
        id: id.to_string(),
        ratio: ratio.unwrap_or_default(),
    };
    (Some(bind), ratio.is_some())
}

/// 裁剪范围：文件里是原图的像素，换成比例。数值不对时当没有裁剪。
fn crop_from(fields: &Map<String, Value>) -> Option<Rect> {
    let get = |name: &str| number(fields, name);
    let (width, height) = (get("naturalWidth")?, get("naturalHeight")?);
    let crop = Rect { x: get("x")? / width, y: get("y")? / height, w: get("width")? / width, h: get("height")? / height };
    let whole = Rect { x: 0., y: 0., w: 1., h: 1. };
    (crop.w > 0. && crop.h > 0. && whole.expanded(0.01).contains_rect(crop)).then_some(crop)
}

/// 文字元素的大小。没写宽高的按内容量出来，和在编辑器里打字时一样算；
/// 这时 x、y 是对齐的那个点（居中的是中心），和 Excalidraw 一样，第一项是要往左上挪多少。
fn text_box(fields: &Map<String, Value>, content: &str, style: &Style) -> (Vec2, (f32, f32)) {
    let given = |name: &str| number(fields, name).filter(|size| *size != 0. || content.is_empty());
    let (width, height) = (given("width"), given("height"));
    if let (Some(width), Some(height)) = (width, height) {
        return (Vec2::default(), (width, height));
    }
    let measure: Measure = render::measure;
    let mut shift = Vec2::default();
    let width = width.unwrap_or_else(|| {
        let width = measure(content, style.font_size, style.font).0;
        shift.x = width / 2. + style.align_in(Kind::Text).shift(width);
        width
    });
    let height = height.unwrap_or_else(|| {
        let height = content.split('\n').count() as f32 * measure("Ag", style.font_size, style.font).1;
        let vertical = align_from(VERTICAL_ALIGNS, text(fields, "verticalAlign"), Align::Start).unwrap_or(Align::Start);
        shift.y = height / 2. + vertical.shift(height);
        height
    });
    (shift, (width, height))
}

/// 缺少的字段用默认值，这样旧版本和其他工具写的文件也能读。类型不认识时返回 None。
fn element_from(value: &Value, files: &HashMap<String, Picture>) -> Option<Parsed> {
    let fields = value.as_object()?;
    if fields.get("isDeleted").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let mut kind = kind_from(text(fields, "type")?)?;
    let custom = fields.get("customData").and_then(Value::as_object);
    let sticky = custom.is_some_and(|data| data.get(STICKY_MARK).and_then(Value::as_bool) == Some(true));
    if kind == Kind::Rectangle && sticky {
        kind = Kind::Sticky;
    }
    if kind == Kind::Ellipse && custom.is_some_and(|data| data.get(COMMENT_MARK).and_then(Value::as_bool) == Some(true)) {
        kind = Kind::Comment;
    }
    let defaults = Style::default();
    let mut style = Style {
        stroke: text(fields, "strokeColor").and_then(Color::parse).unwrap_or(defaults.stroke),
        background: text(fields, "backgroundColor").and_then(Color::parse),
        fill: match text(fields, "fillStyle") {
            Some("solid") => FillStyle::Solid,
            Some("cross-hatch") => FillStyle::CrossHatch,
            _ => FillStyle::Hachure,
        },
        stroke_width: number(fields, "strokeWidth").unwrap_or(defaults.stroke_width).clamp(0.5, MAX_STROKE_WIDTH),
        stroke_style: match text(fields, "strokeStyle") {
            Some("dashed") => StrokeStyle::Dashed,
            Some("dotted") => StrokeStyle::Dotted,
            _ => StrokeStyle::Solid,
        },
        roughness: number(fields, "roughness").map_or(defaults.roughness, |value| value.clamp(0., 2.) as u8),
        // 圆角只对矩形和菱形有意义，其他类型保持默认值，再保存时不会多出字段
        round: !matches!(kind, Kind::Rectangle | Kind::Diamond) || fields.get("roundness").is_some_and(|value| !value.is_null()),
        opacity: number(fields, "opacity").map_or(100, |value| value.clamp(0., 100.) as u8),
        font_size: number(fields, "fontSize").unwrap_or(defaults.font_size).clamp(1., MAX_FONT_SIZE),
        font: match fields.get("fontFamily").and_then(Value::as_u64) {
            Some(FONT_HAND | FONT_HAND_LEGACY) => Font::Hand,
            Some(_) => Font::Normal,
            None => defaults.font,
        },
        arrow: ArrowKind::Straight,
        align: if kind == Kind::Text { align_from(ALIGNS, text(fields, "textAlign"), Align::Start) } else { None },
        vertical_align: None,
    };
    if kind == Kind::Frame && !custom.is_some_and(|data| data.contains_key(FRAME_FILL_MARK)) {
        style.fill = FillStyle::Solid;
    }
    if kind == Kind::Sticky {
        let color = custom.and_then(|data| text(data, STICKY_TEXT_COLOR)).and_then(Color::parse);
        style.stroke = color.unwrap_or(defaults.stroke);
    }
    let seed = fields.get("seed").and_then(Value::as_u64).map_or(1, |value| value as u32);
    // 写在形状里的字位置由形状定，没写坐标也行
    let bound = kind == Kind::Text && text(fields, "containerId").is_some();
    let place = |name: &str| number(fields, name).or(bound.then_some(0.));
    let origin = vec2(place("x")?, place("y")?);
    let mut element = Element::new(kind, text(fields, "id")?.to_string(), seed, style, origin);
    element.angle = number(fields, "angle").unwrap_or(0.);
    element.locked = fields.get("locked").and_then(Value::as_bool).unwrap_or(false);
    element.frame = text(fields, "frameId").map(str::to_string);
    element.groups = fields
        .get("groupIds")
        .and_then(Value::as_array)
        .map(|groups| groups.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();
    let mut exact = [false; 2];
    if kind.has_points() {
        let points: Vec<Vec2> = fields.get("points")?.as_array()?.iter().filter_map(point).collect();
        if points.is_empty() {
            return None;
        }
        element.points = points;
        element.refresh_size();
        let head = |name: &str| fields.get(name).and_then(Value::as_str).map(Head::parse);
        element.start_head = head("startArrowhead");
        element.end_head = head("endArrowhead");
        if kind.is_linear() {
            (element.start_bind, exact[0]) = bind_from(fields, "startBinding");
            (element.end_bind, exact[1]) = bind_from(fields, "endBinding");
            let rounded = fields.get("roundness").is_some_and(|value| !value.is_null());
            let bent = element.points.len() > 2;
            // 以前的版本没有记走法：多个点而且横平竖直的就是折线。首尾相接的是画出来的图形，不是
            element.style.arrow = if fields.get("elbowed").and_then(Value::as_bool) == Some(true)
                || (bent && !element.is_loop() && route::orthogonal(&element.points))
            {
                ArrowKind::Elbow
            } else if rounded && bent {
                ArrowKind::Curve
            } else {
                ArrowKind::Straight
            };
            let fixed: Vec<usize> = match fields.get("fixedSegments").and_then(Value::as_array) {
                Some(segments) if element.style.arrow == ArrowKind::Elbow => segments
                    .iter()
                    .filter_map(|segment| (segment.get("index")?.as_u64()? as usize).checked_sub(1))
                    .collect(),
                _ => Vec::new(),
            };
            if !fixed.is_empty() {
                let (points, fixed) = elbow::tidy(&element.absolute_points(), &fixed);
                element.set_absolute_points(&points);
                element.fixed = fixed;
            }
        }
    } else {
        let (width, height) = if kind == Kind::Text {
            let content = text(fields, "originalText").or_else(|| text(fields, "text"))?;
            element.text = content.replace("\r\n", "\n");
            let (shift, size) = text_box(fields, &element.text, &element.style);
            element.x -= shift.x;
            element.y -= shift.y;
            size
        } else {
            (number(fields, "width")?, number(fields, "height")?)
        };
        // 旧文件里宽高可以是负数
        element.x += width.min(0.);
        element.y += height.min(0.);
        (element.width, element.height) = (width.abs(), height.abs());
    }
    match kind {
        Kind::Frame => element.text = text(fields, "name").unwrap_or_default().to_string(),
        Kind::Comment => {
            element.text = custom.and_then(|data| text(data, COMMENT_TEXT)).unwrap_or_default().to_string();
            element.resolved = custom.and_then(|data| data.get(COMMENT_RESOLVED)).and_then(Value::as_bool).unwrap_or(false);
            element.on = custom.and_then(|data| data.get(COMMENT_ON)).and_then(Value::as_object).and_then(|on| {
                let part = |name| Some(number(on, name)?.clamp(0., 1.));
                Some(Bind { id: text(on, "id")?.to_string(), ratio: vec2(part("x")?, part("y")?) })
            });
            let replies = custom.and_then(|data| data.get(COMMENT_REPLIES)).and_then(Value::as_array);
            element.replies = replies
                .into_iter()
                .flatten()
                .filter_map(Value::as_object)
                .filter_map(|reply| {
                    Some(Reply {
                        text: text(reply, COMMENT_TEXT)?.to_string(),
                        date: text(reply, DATE).unwrap_or_default().to_string(),
                    })
                })
                .collect();
        }
        // 找不到内容的图片没有东西可画
        Kind::Image => {
            let picture = files.get(text(fields, "fileId")?)?.clone();
            let cropped = fields.get("crop").is_some_and(|crop| !crop.is_null());
            if let Some((width, height)) = picture::upright_box(&picture, (element.width, element.height)).filter(|_| !cropped) {
                let center = element.center();
                (element.x, element.y) = (center.x - width / 2., center.y - height / 2.);
                (element.width, element.height) = (width, height);
            }
            element.picture = Some(picture);
            element.crop = fields.get("crop").and_then(Value::as_object).and_then(crop_from);
            let scale = fields.get("scale").and_then(point).unwrap_or(vec2(1., 1.));
            element.flip = (scale.x < 0., scale.y < 0.);
        }
        _ => {}
    }
    if matches!(kind, Kind::Sticky | Kind::Comment) {
        element.date = custom.and_then(|data| text(data, DATE)).unwrap_or_default().to_string();
    }
    Some(Parsed {
        element,
        container: text(fields, "containerId").map(str::to_string),
        aligns: (
            align_from(ALIGNS, text(fields, "textAlign"), Align::Center),
            align_from(VERTICAL_ALIGNS, text(fields, "verticalAlign"), Align::Center),
        ),
        label_at: number(fields, "labelPosition").map(|at| at.clamp(0., 1.)),
        exact,
    })
}

/// 把绑在形状或连线上的文字合并进去。
fn absorb(target: &mut Element, label: Parsed) {
    let Parsed { element, label_at, aligns, .. } = label;
    if let Some(kept) = element.kept {
        Arc::make_mut(target.kept.get_or_insert_default()).label = kept.own.clone();
    }
    target.text = element.text;
    target.style.font_size = element.style.font_size;
    target.style.font = element.style.font;
    if target.kind.is_container() {
        (target.style.align, target.style.vertical_align) = aligns;
    }
    // 便签的文字颜色本来就单独存；其他形状只在文字和边框不同色时记下来
    let color = element.style.stroke;
    target.text_color = (target.kind != Kind::Sticky && color != target.style.stroke).then_some(color);
    if let Some(at) = label_at.filter(|_| target.kind.is_linear()) {
        target.label_at = at;
    }
}

fn takes_label(element: &Element) -> bool {
    element.kind.is_container() || element.kind.is_linear()
}

fn pictures_from(value: &Value) -> HashMap<String, Picture> {
    let Some(files) = value.get("files").and_then(Value::as_object) else {
        return HashMap::new();
    };
    files
        .iter()
        .filter_map(|(id, file)| Some((id.clone(), picture::from_data_url(id, file.get("dataURL")?.as_str()?)?)))
        .collect()
}

fn document(kind: &str, elements: &[Element], measure: Measure) -> Value {
    let mut bound: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut files = Map::new();
    for element in elements {
        for bind in [&element.start_bind, &element.end_bind].into_iter().flatten() {
            let arrows = bound.entry(bind.id.as_str()).or_default();
            if !arrows.contains(&element.id.as_str()) {
                arrows.push(&element.id);
            }
        }
        if let Some(picture) = &element.picture {
            files.entry(picture.id.clone()).or_insert_with(|| {
                json!({
                    "id": picture.id,
                    "mimeType": picture.mime,
                    "dataURL": picture::data_url(picture),
                    "created": 1,
                    "lastRetrieved": 1,
                })
            });
        }
    }
    let mut values = Vec::new();
    for element in elements {
        let arrows = bound.get(element.id.as_str()).map_or(&[][..], Vec::as_slice);
        element_values(element, arrows, measure, &mut values);
    }
    json!({ "type": kind, "elements": values, "files": files })
}

fn build_file_value(elements: &[Element], extras: &SceneExtras, measure: Measure) -> Value {
    let mut value = document(FILE_TYPE, elements, measure);
    let fields = value.as_object_mut().expect("document is an object");
    if !extras.passthrough.is_empty()
        && let Some(arr) = fields.get_mut("elements").and_then(Value::as_array_mut)
    {
        arr.extend(extras.passthrough.iter().cloned());
    }
    if !extras.passthrough_files.is_empty()
        && let Some(files_map) = fields.get_mut("files").and_then(Value::as_object_mut)
    {
        for (id, entry) in &extras.passthrough_files {
            files_map.entry(id.clone()).or_insert_with(|| entry.clone());
        }
    }
    fields.insert("version".into(), json!(FORMAT_VERSION));
    fields.insert("source".into(), json!(SOURCE));
    fields.insert(
        "appState".into(),
        extras
            .app_state
            .clone()
            .unwrap_or_else(|| json!({ "viewBackgroundColor": "#ffffff", "gridSize": null })),
    );
    value
}

/// 测试用：不带原文件里其他内容的保存
#[cfg(test)]
pub fn save(elements: &[Element], measure: Measure) -> String {
    save_with_extras(elements, &SceneExtras::default(), measure)
}

pub fn save_with_extras(elements: &[Element], extras: &SceneExtras, measure: Measure) -> String {
    serde_json::to_string_pretty(&build_file_value(elements, extras, measure))
        .expect("values built here always serialize")
}

/// 紧凑单行 Excalidraw v2 JSON（用于 Markdown `excalidraw` 围栏块与 `.excalidraw.svg` 内嵌元数据）。
pub fn save_compact(elements: &[Element], measure: Measure) -> String {
    save_compact_with_extras(elements, &SceneExtras::default(), measure)
}

pub fn save_compact_with_extras(elements: &[Element], extras: &SceneExtras, measure: Measure) -> String {
    serde_json::to_string(&build_file_value(elements, extras, measure))
        .expect("values built here always serialize")
}

fn load_as(kind: &str, content: &str) -> Option<Loaded> {
    let value: Value = serde_json::from_str(content).ok()?;
    if value.get("type")?.as_str()? != kind {
        return None;
    }
    let items = value.get("elements")?.as_array()?;
    let raw_files = value.get("files").and_then(Value::as_object);
    let live = items
        .iter()
        .filter(|item| item.get("isDeleted").and_then(Value::as_bool) != Some(true) && !shorthand::is_camera(item))
        .count();
    let files = pictures_from(&value);
    let mut parsed: Vec<Parsed> = Vec::new();
    let mut passthrough: Vec<Value> = Vec::new();
    let mut passthrough_files: Map<String, Value> = Map::new();
    let ids = shorthand::Ids::of(items);
    for (index, item) in items.iter().enumerate() {
        if item.get("isDeleted").and_then(Value::as_bool) == Some(true) || shorthand::is_camera(item) {
            continue;
        }
        let full = shorthand::complete(item, index, &ids);
        if let Some(mut p) = element_from(&full, &files) {
            let own = item.as_object().map(kept_fields).unwrap_or_default();
            if !own.is_empty() {
                p.element.kept = Some(Arc::new(Kept { own, ..Kept::default() }));
            }
            // 另外还有绑在它上面的文字元素时，下面合并时以那个为准
            if takes_label(&p.element)
                && let Some(label) = shorthand::label(&full).and_then(|label| element_from(&label, &files))
            {
                absorb(&mut p.element, label);
            }
            parsed.push(p);
        } else if let Some(obj) = item.as_object() {
            // 读不进来的原样保留，避免往返丢数据：未知类型（embeddable、iframe、未来的新元素），
            // 也包括内容还没同步下来的图片、缺字段的元素
            if let Some(fid) = obj.get("fileId").and_then(Value::as_str)
                && let Some(raw_entry) = raw_files.and_then(|m| m.get(fid))
            {
                passthrough_files.insert(fid.to_string(), raw_entry.clone());
            }
            passthrough.push(item.clone());
        }
    }
    let app_state = value.get("appState").cloned();

    // 绑在形状和连线上的文字合并进去
    let mut merged = 0;
    let labels: Vec<(usize, String)> = parsed
        .iter()
        .enumerate()
        .filter(|(_, item)| item.element.kind == Kind::Text)
        .filter_map(|(index, item)| Some((index, item.container.clone()?)))
        .collect();
    let mut absorbed = Vec::new();
    for (index, container) in labels {
        let Some(target) = parsed.iter().position(|item| item.element.id == container && takes_label(&item.element)) else {
            continue;
        };
        let label = parsed[index].clone();
        absorb(&mut parsed[target].element, label);
        absorbed.push(index);
        merged += 1;
    }
    for index in absorbed.into_iter().rev() {
        parsed.remove(index);
    }

    // 指向不存在的元素的连接和画框去掉，没写位置的连接点按端点现在的位置算
    let targets: HashMap<String, Element> = parsed
        .iter()
        .filter(|item| item.element.kind.can_bind() || item.element.kind == Kind::Frame)
        .map(|item| (item.element.id.clone(), item.element.clone()))
        .collect();
    let mut elements = Vec::with_capacity(parsed.len());
    for Parsed { mut element, exact, .. } in parsed {
        if element.frame.as_ref().is_some_and(|id| targets.get(id).is_none_or(|frame| frame.kind != Kind::Frame)) {
            element.frame = None;
        }
        let ends = element.absolute_points();
        let center = element.center();
        let end = |index: usize| ends.get(index).map(|point| point.rotated_around(center, element.angle));
        let fix = |bind: Option<Bind>, exact: bool, end: Option<Vec2>| {
            let mut bind = bind?;
            let target = targets.get(&bind.id).filter(|target| target.kind.can_bind())?;
            if !exact {
                bind.ratio = target.ratio_of(end?);
            }
            Some(bind)
        };
        element.start_bind = fix(element.start_bind.take(), exact[0], end(0));
        element.end_bind = fix(element.end_bind.take(), exact[1], end(ends.len().saturating_sub(1)));
        elements.push(element);
    }
    Some(Loaded {
        skipped: live - elements.len() - merged,
        elements,
        extras: SceneExtras {
            passthrough,
            passthrough_files,
            app_state,
        },
    })
}

/// 不是 Excalidraw 文件时返回 None。
pub fn load(content: &str) -> Option<Loaded> {
    load_as(FILE_TYPE, content)
}

pub fn to_clipboard(elements: &[Element], measure: Measure) -> String {
    document(CLIPBOARD_TYPE, elements, measure).to_string()
}

/// 剪贴板里不是画布元素时返回 None，调用方把它当普通文字处理。
pub fn from_clipboard(content: &str) -> Option<Vec<Element>> {
    Some(load_as(CLIPBOARD_TYPE, content)?.elements)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::whiteboard::core::layout::tests::measure;
    use crate::whiteboard::core::model::tests::element;

    fn samples() -> Vec<Element> {
        let mut rect = element(Kind::Rectangle, 10., 20., 100., 50.);
        rect.style.background = Some(Color(0xa5, 0xd8, 0xff));
        rect.style.fill = FillStyle::CrossHatch;
        rect.style.stroke_style = StrokeStyle::Dotted;
        rect.style.opacity = 60;
        rect.angle = 0.5;
        let mut diamond = element(Kind::Diamond, 0., 0., 40., 40.);
        diamond.style.round = false;
        diamond.style.roughness = 2;
        let mut arrow = element(Kind::Arrow, 5., 5., 80., -30.);
        arrow.start_head = Some(Head::Arrow);
        let mut draw = element(Kind::Draw, 0., 0., 3., 4.);
        draw.points.push(vec2(9., -2.));
        draw.refresh_size();
        let mut text = element(Kind::Text, 30., 40., 60., 25.);
        text.text = "第一行\nsecond".into();
        text.style.font_size = 28.;
        vec![rect, diamond, element(Kind::Ellipse, 1., 2., 30., 20.), element(Kind::Line, 0., 0., 10., 10.), arrow, draw, text]
    }

    /// 画框、里面带文字的矩形、便签、连在两者之间的箭头、一张图片。
    fn diagram() -> Vec<Element> {
        let mut frame = element(Kind::Frame, 0., 0., 600., 400.);
        frame.text = "流程".into();
        let mut step = element(Kind::Rectangle, 40., 40., 160., 80.);
        step.text = "开始 start".into();
        step.style.font_size = 16.;
        step.frame = Some(frame.id.clone());
        let mut note = element(Kind::Sticky, 300., 40., 200., 200.);
        note.text = "记得\n检查".into();
        note.style.background = Some(Color(0xb2, 0xf2, 0xbb));
        note.style.fill = FillStyle::Solid;
        note.frame = Some(frame.id.clone());
        let mut arrow = element(Kind::Arrow, 200., 80., 100., 60.);
        arrow.start_bind = Some(Bind { id: step.id.clone(), ratio: vec2(1., 0.5) });
        arrow.end_bind = Some(Bind { id: note.id.clone(), ratio: vec2(0., 0.5) });
        arrow.frame = Some(frame.id.clone());
        note.date = "2026-11-11".into();
        let mut image = element(Kind::Image, 40., 200., 40., 20.);
        image.picture = picture::from_data_url("file-1", "data:image/svg+xml;base64,PHN2Zy8+");
        let mut comment = element(Kind::Comment, 500., 300., 28., 28.);
        comment.text = "这里再确认一下\n第二行".into();
        comment.date = "2026-11-11 09:30".into();
        comment.replies = vec![Reply { text: "已经改了".into(), date: "2026-11-11 10:00".into() }];
        comment.resolved = true;
        comment.on = Some(Bind { id: step.id.clone(), ratio: vec2(0.25, 0.75) });
        comment.style.background = Some(COMMENT_COLOR);
        comment.style.fill = FillStyle::Solid;
        vec![frame, step, note, arrow, image, comment]
    }

    #[test]
    fn excalidraw_only_attributes_survive_editing() {
        let mut image = element(Kind::Image, 40., 200., 50., 40.);
        image.picture = picture::from_data_url("file-1", "data:image/svg+xml;base64,PHN2Zy8+");
        let drawn = [samples(), vec![image]].concat();
        let mut value: Value = serde_json::from_str(&save(&drawn, measure)).unwrap();
        let items = value["elements"].as_array_mut().unwrap();
        items[0]["link"] = json!("https://example.com");
        items[0]["locked"] = json!(true);
        items[0]["customData"] = json!({ "tool": 1, "date": "theirs" });
        items[5]["pressures"] = json!([0.1, 0.5, 0.9]);
        items[5]["simulatePressure"] = json!(false);
        items[6]["textAlign"] = json!("right");
        items[7]["scale"] = json!([-1, 1]);
        items[7]["crop"] = json!({ "x": 10, "y": 0, "width": 50, "height": 40, "naturalWidth": 100, "naturalHeight": 80 });
        assert_eq!(items[5]["points"].as_array().unwrap().len(), 3);
        let loaded = load(&value.to_string()).unwrap();
        let mut elements = loaded.elements;
        assert_eq!((elements[7].flip, elements[7].crop), ((true, false), Some(Rect { x: 0.1, y: 0., w: 0.5, h: 0.5 })));
        elements[0].x += 50.;
        let saved: Value = serde_json::from_str(&save_with_extras(&elements, &loaded.extras, measure)).unwrap();
        let items = &saved["elements"];
        assert_eq!(items[0]["x"], json!(60.0));
        assert_eq!(items[0]["link"], json!("https://example.com"));
        assert_eq!(items[0]["locked"], json!(true));
        assert_eq!(items[0]["customData"], json!({ "tool": 1, "date": "theirs" }));
        assert_eq!(items[5]["pressures"], json!([0.1, 0.5, 0.9]));
        assert_eq!(items[5]["simulatePressure"], json!(false));
        assert_eq!(items[6]["textAlign"], json!("right"));
        assert_eq!((&items[7]["scale"], &items[7]["crop"]["x"]), (&json!([-1, 1]), &json!(10)));
        // 没有这些属性的元素还是原来的样子
        assert_eq!(items[1]["link"], Value::Null);
        assert_eq!(items[1]["locked"], json!(false));
        // 笔迹的点变了，旧的压力对不上就不带回去；在 Plume 里解锁、换过对齐的以换过的为准
        elements[5].points.pop();
        elements[0].locked = false;
        elements[6].style.align = None;
        let saved: Value = serde_json::from_str(&save_with_extras(&elements, &loaded.extras, measure)).unwrap();
        assert_eq!(saved["elements"][5]["pressures"], json!([]));
        assert_eq!(saved["elements"][5]["simulatePressure"], json!(true));
        assert_eq!((&saved["elements"][0]["locked"], &saved["elements"][6]["textAlign"]), (&json!(false), &json!("left")));
    }

    #[test]
    fn a_closed_line_stays_a_shape_and_an_open_one_can_be_an_elbow() {
        let line = |id: &str, points: Value| json!({ "id": id, "type": "line", "x": 0, "y": 0, "width": 100, "height": 50, "backgroundColor": "#a5d8ff", "points": points });
        let content = json!({ "type": "excalidraw", "elements": [
            line("loop", json!([[0, 0], [100, 0], [100, 50], [0, 50], [0, 0]])),
            line("open", json!([[0, 0], [100, 0], [100, 50]])),
        ] });
        let elements = load(&content.to_string()).unwrap().elements;
        assert!(elements[0].is_loop() && elements[0].hit(vec2(50., 25.), 1.));
        assert!(elements[1].is_elbow() && !elements[1].is_loop());
    }

    #[test]
    fn copies_carry_links_and_label_alignment() {
        let mut value: Value = serde_json::from_str(&save(&diagram(), measure)).unwrap();
        for item in value["elements"].as_array_mut().unwrap() {
            match item["id"].as_str().unwrap() {
                "Rectangle-40-40" => item["link"] = json!("https://example.com"),
                "Rectangle-40-40-label" => item["textAlign"] = json!("left"),
                _ => {}
            }
        }
        let loaded = load(&value.to_string()).unwrap();
        let pasted = from_clipboard(&to_clipboard(&loaded.elements, measure)).unwrap();
        assert_eq!(pasted, loaded.elements);

        let mut editor = crate::whiteboard::interaction::editor::Editor::new(measure, 1);
        editor.restore(loaded.elements);
        editor.select_all();
        editor.duplicate_selected();
        let saved: Value = serde_json::from_str(&save(&editor.elements, measure)).unwrap();
        let count = |name: &str, wanted: &str| saved["elements"].as_array().unwrap().iter().filter(|item| item[name] == wanted).count();
        assert_eq!((count("link", "https://example.com"), count("textAlign", "left")), (2, 2));
    }

    #[test]
    fn saved_file_loads_back_unchanged() {
        for elements in [samples(), diagram()] {
            let loaded = load(&save(&elements, measure)).unwrap();
            assert_eq!(loaded.skipped, 0);
            assert_eq!(loaded.elements, elements);
        }
    }

    #[test]
    fn saved_file_has_the_fields_excalidraw_expects() {
        let value: Value = serde_json::from_str(&save(&samples(), measure)).unwrap();
        assert_eq!(value["type"], "excalidraw");
        assert_eq!(value["version"], 2);
        let rect = &value["elements"][0];
        assert_eq!(rect["backgroundColor"], "#a5d8ff");
        assert_eq!(rect["roundness"]["type"], 3);
        assert_eq!(value["elements"][1]["roundness"], Value::Null);
        assert_eq!(value["elements"][2]["backgroundColor"], "transparent");
        assert_eq!(value["elements"][4]["endArrowhead"], "arrow");
        assert_eq!(value["elements"][4]["points"][1], json!([80.0, -30.0]));
        assert_eq!(value["elements"][5]["type"], "freedraw");
        assert_eq!(value["elements"][6]["originalText"], "第一行\nsecond");
    }

    #[test]
    fn labels_frames_and_bindings_use_the_excalidraw_layout() {
        let value: Value = serde_json::from_str(&save(&diagram(), measure)).unwrap();
        let items = value["elements"].as_array().unwrap();
        let find = |id: &str| items.iter().find(|item| item["id"] == id).unwrap();
        let frame = find("Frame-0-0");
        assert_eq!((&frame["type"], &frame["name"]), (&json!("frame"), &json!("流程")));

        let step = find("Rectangle-40-40");
        assert_eq!(step["frameId"], "Frame-0-0");
        assert_eq!(
            step["boundElements"],
            json!([{ "type": "text", "id": "Rectangle-40-40-label" }, { "type": "arrow", "id": "Arrow-200-80" }])
        );
        let label = find("Rectangle-40-40-label");
        assert_eq!(label["containerId"], "Rectangle-40-40");
        assert_eq!((&label["textAlign"], &label["verticalAlign"]), (&json!("center"), &json!("middle")));
        assert_eq!(label["fontSize"], 16.0);
        // 文字在矩形里居中：8 个字符宽 64，矩形宽 160
        assert_eq!((&label["x"], &label["width"]), (&json!(88.0), &json!(64.0)));

        let note = find("Sticky-300-40");
        assert_eq!((&note["type"], &note["fillStyle"]), (&json!("rectangle"), &json!("solid")));
        assert_eq!(note["customData"][STICKY_MARK], true);
        assert_eq!(note["customData"][DATE], "2026-11-11");
        // 评论是一个带标记的小圆，内容不作为文字元素写出去
        let comment = find("Comment-500-300");
        assert_eq!((&comment["type"], &comment["customData"][COMMENT_MARK]), (&json!("ellipse"), &json!(true)));
        assert_eq!(comment["customData"][COMMENT_TEXT], "这里再确认一下\n第二行");
        assert_eq!(comment["customData"][COMMENT_REPLIES][0][COMMENT_TEXT], "已经改了");
        assert_eq!(comment["customData"][COMMENT_RESOLVED], true);
        assert_eq!(comment["customData"][COMMENT_ON], json!({ "id": "Rectangle-40-40", "x": 0.25, "y": 0.75 }));
        assert_eq!((&comment["x"], &comment["y"]), (&json!(500.0), &json!(300.0)));
        assert!(items.iter().all(|item| item["id"] != "Comment-500-300-label"));
        assert_eq!(find("Sticky-300-40-label")["text"], "记得\n检查");

        let arrow = find("Arrow-200-80");
        assert_eq!(arrow["startBinding"]["elementId"], "Rectangle-40-40");
        assert_eq!(arrow["endBinding"]["fixedPoint"], json!([0.0, 0.5]));

        let image = find("Image-40-200");
        assert_eq!(image["fileId"], "file-1");
        assert_eq!(value["files"]["file-1"]["mimeType"], "image/svg+xml");
    }

    #[test]
    fn excalidraw_bound_text_and_bindings_are_read() {
        let content = r##"{"type":"excalidraw","elements":[
            {"id":"box","type":"rectangle","x":0,"y":0,"width":100,"height":50,
             "boundElements":[{"type":"text","id":"t"},{"type":"arrow","id":"a"}]},
            {"id":"t","type":"text","x":10,"y":10,"width":50,"height":20,"text":"hello\nworld",
             "originalText":"hello world","fontSize":16,"containerId":"box"},
            {"id":"a","type":"arrow","x":100,"y":25,"points":[[0,0],[80,0]],
             "startBinding":{"elementId":"box","focus":0,"gap":4},"endBinding":{"elementId":"gone","focus":0,"gap":1}},
            {"id":"l","type":"text","x":120,"y":0,"width":20,"height":20,"text":"yes","containerId":"a"},
            {"id":"f","type":"frame","x":-10,"y":-10,"width":300,"height":200,"name":null},
            {"id":"lost","type":"ellipse","x":0,"y":0,"width":5,"height":5,"frameId":"nowhere"}
        ]}"##;
        let loaded = load(content).unwrap();
        assert_eq!(loaded.skipped, 0);
        let find = |id: &str| loaded.elements.iter().find(|element| element.id == id).unwrap();
        // 连线上的文字合并进连线
        assert_eq!(loaded.elements.len(), 4);
        assert_eq!((find("box").text.as_str(), find("box").style.font_size), ("hello world", 16.));
        // 没写连接位置时按端点所在的地方算：矩形右边的中点
        assert_eq!(find("a").start_bind, Some(Bind { id: "box".into(), ratio: vec2(1., 0.5) }));
        assert_eq!(find("a").end_bind, None);
        assert_eq!(find("a").text, "yes");
        assert_eq!((find("f").kind, find("f").text.as_str()), (Kind::Frame, ""));
        assert_eq!(find("lost").frame, None);
    }

    #[test]
    fn clipboard_round_trips_and_is_not_a_file() {
        let elements = samples();
        let copied = to_clipboard(&elements, measure);
        assert_eq!(from_clipboard(&copied).unwrap(), elements);
        assert_eq!(from_clipboard(&to_clipboard(&diagram(), measure)).unwrap(), diagram());
        assert!(load(&copied).is_none());
        assert!(from_clipboard("just some text").is_none());
        assert!(from_clipboard(&save(&elements, measure)).is_none());
    }

    #[test]
    fn unsupported_and_deleted_elements_are_left_out() {
        let content = r##"{"type":"excalidraw","elements":[
            {"id":"a","type":"embeddable","x":0,"y":0,"width":10,"height":10},
            {"id":"b","type":"rectangle","x":0,"y":0,"width":10,"height":10,"isDeleted":true},
            {"id":"c","type":"ellipse","x":1,"y":2,"width":10,"height":10},
            {"id":"d","type":"image","x":0,"y":0,"width":10,"height":10,"fileId":"missing"}
        ]}"##;
        let loaded = load(content).unwrap();
        assert_eq!(loaded.skipped, 2);
        assert_eq!(loaded.elements.len(), 1);
        assert_eq!(loaded.elements[0].id, "c");
    }

    #[test]
    fn missing_fields_use_defaults() {
        let content = r##"{"type":"excalidraw","elements":[
            {"id":"c","type":"rectangle","x":50,"y":60,"width":-20,"height":10,"strokeColor":"#e03131"}
        ]}"##;
        let rect = &load(content).unwrap().elements[0];
        assert_eq!((rect.x, rect.width), (30., 20.));
        assert_eq!(rect.style.stroke, Color(0xe0, 0x31, 0x31));
        assert_eq!(rect.style.background, None);
        assert_eq!(rect.style.opacity, 100);
        assert!(!rect.style.round);
    }

    fn scene(elements: &str) -> Loaded {
        load(&format!(r#"{{"type":"excalidraw","elements":[{elements}]}}"#)).unwrap()
    }

    #[test]
    fn labels_written_inside_shapes_and_lines_are_read() {
        let loaded = scene(
            r##"{"id":"a","type":"rectangle","x":0,"y":0,"width":160,"height":60,"strokeColor":"#e03131","fontFamily":2,
                 "label":{"text":"编码器","fontSize":16,"textAlign":"left","verticalAlign":"top"}},
                {"id":"b","type":"ellipse","x":300,"y":0,"width":160,"height":60,"label":"解码器"},
                {"id":"c","type":"arrow","x":160,"y":30,"points":[[0,0],[140,0]],"label":{"text":"z","strokeColor":"#1971c2"}},
                {"id":"d","type":"diamond","x":0,"y":200,"width":90,"height":90,"label":{"text":" "}}"##,
        );
        assert_eq!((loaded.elements.len(), loaded.skipped), (4, 0));
        let [a, b, c, d] = &loaded.elements[..] else { panic!() };
        assert_eq!((a.text.as_str(), a.style.font_size, a.style.font), ("编码器", 16., Font::Normal));
        assert_eq!((a.style.align, a.style.vertical_align), (Some(Align::Start), Some(Align::Start)));
        // 没写颜色时跟着边框
        assert_eq!(a.text_color, None);
        assert_eq!((b.text.as_str(), b.style.font_size), ("解码器", Style::default().font_size));
        assert_eq!((c.text.as_str(), c.text_color), ("z", Some(Color(0x19, 0x71, 0xc2))));
        assert_eq!(d.text, "");
        // 保存成标准格式，再打开还是一样
        let saved = save(&loaded.elements, measure);
        assert!(!saved.contains(r#""label""#));
        assert_eq!(load(&saved).unwrap().elements, loaded.elements);
    }

    #[test]
    fn a_bound_text_element_wins_over_the_label_written_inside() {
        let shape = r##"{"id":"a","type":"rectangle","x":0,"y":0,"width":160,"height":60,"label":{"text":"旧","strokeColor":"#e03131"}}"##;
        // 绑定的文字没写坐标和宽高也认得
        let bound = r#"{"id":"t","type":"text","text":"新","containerId":"a"}"#;
        for elements in [format!("{shape},{bound}"), format!("{bound},{shape}")] {
            let loaded = scene(&elements);
            assert_eq!((loaded.elements.len(), loaded.skipped), (1, 0));
            assert_eq!((loaded.elements[0].text.as_str(), loaded.elements[0].text_color), ("新", None));
        }
    }

    #[test]
    fn text_without_a_size_is_measured() {
        let loaded = scene(
            r#"{"id":"a","type":"text","x":100,"y":50,"text":"EGFR\n信号","fontSize":18},
               {"id":"b","type":"text","x":100,"y":50,"text":"EGFR\n信号","fontSize":18,"textAlign":"center","verticalAlign":"middle"},
               {"id":"c","type":"text","x":100,"y":50,"width":0,"height":0,"text":"EGFR\n信号","fontSize":18,"textAlign":"right"},
               {"id":"d","type":"text","x":100,"y":50,"width":70,"height":30,"text":"EGFR","textAlign":"center"}"#,
        );
        assert_eq!(loaded.skipped, 0);
        let [a, b, c, d] = &loaded.elements[..] else { panic!() };
        let font = a.style.font;
        let (width, height) = (render::measure("EGFR\n信号", 18., font).0, 2. * render::measure("Ag", 18., font).1);
        assert!(width > 0. && height > 0.);
        for text in [a, b, c] {
            assert_eq!((text.width, text.height), (width, height));
        }
        assert_eq!((a.x, a.y), (100., 50.));
        // 居中、靠右时写的坐标是对齐的那个点
        assert_eq!((b.x, b.y), (100. - width / 2., 50. - height / 2.));
        assert_eq!((c.x, c.y), (100. - width, 50.));
        // 写了宽高的照旧
        assert_eq!((d.x, d.y, d.width, d.height), (100., 50., 70., 30.));
    }

    #[test]
    fn missing_ids_points_and_short_bindings_are_filled_in() {
        let content = r#"{"type":"rectangle","x":0,"y":0,"width":80,"height":40},
            {"type":"cameraUpdate","x":0,"y":0,"width":800,"height":600},
            {"id":"element-0","type":"rectangle","x":200,"y":0,"width":80,"height":40},
            {"type":"arrow","x":80,"y":20,"width":120,"height":0,"start":{"id":"element-0-"},"end":{"id":"element-0"}}"#;
        let loaded = scene(content);
        assert_eq!(loaded.skipped, 0);
        let ids: Vec<&str> = loaded.elements.iter().map(|element| element.id.as_str()).collect();
        assert_eq!(ids, ["element-0-", "element-0", "element-3"]);
        let arrow = &loaded.elements[2];
        assert_eq!(arrow.points, [vec2(0., 0.), vec2(120., 0.)]);
        assert_eq!(arrow.start_bind, Some(Bind { id: "element-0-".into(), ratio: vec2(1., 0.5) }));
        assert_eq!(arrow.end_bind, Some(Bind { id: "element-0".into(), ratio: vec2(0., 0.5) }));
        // 每次读出来都一样
        assert_eq!(scene(content).elements, loaded.elements);
    }

    #[test]
    fn line_types_survive_a_round_trip_and_old_files_are_recognised() {
        let mut elbow = element(Kind::Arrow, 0., 0., 100., 60.);
        elbow.style.arrow = ArrowKind::Elbow;
        elbow.points = vec![vec2(0., 0.), vec2(50., 0.), vec2(50., 60.), vec2(100., 60.)];
        let mut curve = element(Kind::Line, 0., 100., 100., 0.);
        curve.style.arrow = ArrowKind::Curve;
        curve.points = vec![vec2(0., 0.), vec2(50., 30.), vec2(100., 0.)];
        curve.refresh_size();
        let straight = element(Kind::Arrow, 0., 200., 100., 60.);
        let saved = save(&[elbow.clone(), curve.clone(), straight.clone()], measure);
        let value: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(value["elements"][0]["elbowed"], json!(true));
        assert_eq!(value["elements"][1]["roundness"]["type"], json!(2));
        assert!(value["elements"][2].get("elbowed").is_none());
        let loaded = load(&saved).unwrap().elements;
        assert_eq!(loaded, vec![elbow, curve, straight]);

        // 0.3.0 及以前导入的流程图连线没有记走法，按横平竖直认出来
        let old = saved.replace("\"elbowed\": true", "\"elbowed\": false");
        assert_eq!(load(&old).unwrap().elements[0].style.arrow, ArrowKind::Elbow);
    }

    #[test]
    fn hand_adjusted_elbow_segments_from_excalidraw_are_kept() {
        // Excalidraw 存的样子：index 是固定的那段终点的序号，start、end 是那段的两头
        let content = r##"{"type":"excalidraw","elements":[
            {"id":"a","type":"arrow","x":120,"y":127.5,"width":195,"height":34.15,"angle":0,
             "points":[[0,0],[44,0],[44,-20],[195,-20],[195,14.15]],
             "elbowed":true,"roundness":null,"startArrowhead":null,"endArrowhead":"arrow",
             "fixedSegments":[{"index":3,"start":[44,-20],"end":[195,-20]}],
             "startIsSpecial":false,"endIsSpecial":false,"startBinding":null,"endBinding":null}
        ]}"##;
        let loaded = load(content).unwrap().elements;
        let arrow = &loaded[0];
        assert_eq!((arrow.style.arrow, arrow.fixed.clone()), (ArrowKind::Elbow, vec![2]));
        let saved: Value = serde_json::from_str(&save(&loaded, measure)).unwrap();
        assert_eq!(saved["elements"][0]["fixedSegments"], json!([{ "index": 3, "start": [44., -20.], "end": [195., -20.] }]));
        // 首尾两段写成固定的也不算
        let odd = content.replace(r#""index":3"#, r#""index":1"#);
        assert!(load(&odd).unwrap().elements[0].fixed.is_empty());
    }

    #[test]
    fn text_on_a_line_is_saved_as_its_bound_text() {
        let mut arrow = element(Kind::Arrow, 0., 0., 200., 100.);
        arrow.points = vec![vec2(0., 0.), vec2(200., 0.), vec2(200., 100.)];
        arrow.style.arrow = ArrowKind::Elbow;
        arrow.text = "是".into();
        let saved = save(std::slice::from_ref(&arrow), measure);
        let value: Value = serde_json::from_str(&saved).unwrap();
        let items = value["elements"].as_array().unwrap();
        let label = items.iter().find(|item| item["type"] == "text").unwrap();
        assert_eq!(label["containerId"], arrow.id.as_str());
        assert_eq!(items[0]["boundElements"][0]["id"], label["id"]);
        // 文字在线走到一半的地方：拐角那里
        let (x, y) = (label["x"].as_f64().unwrap() as f32, label["y"].as_f64().unwrap() as f32);
        let (w, h) = (label["width"].as_f64().unwrap() as f32, label["height"].as_f64().unwrap() as f32);
        assert!(((x + w / 2.) - 150.).abs() < 0.5 && (y + h / 2.).abs() < 0.5, "{x} {y} {w} {h}");
        // Excalidraw 也按线长的一半放，不是放在中间那个拐角上
        assert_eq!(label["labelPosition"], 0.5);
        assert_eq!(load(&saved).unwrap().elements, vec![arrow.clone()]);
        // 不在正中间的（导入的图表会这样放）也照样存、照样读，没写的按一半算
        arrow.label_at = 0.25;
        let saved = save(std::slice::from_ref(&arrow), measure);
        assert!(saved.contains(r#""labelPosition": 0.25"#));
        assert_eq!(load(&saved).unwrap().elements, vec![arrow]);
        let old = saved.replace(r#""labelPosition": 0.25"#, r#""labelPosition": null"#);
        assert_eq!(load(&old).unwrap().elements[0].label_at, 0.5);
    }

    #[test]
    fn every_excalidraw_arrowhead_survives_a_round_trip() {
        let mut arrows = Vec::new();
        for (index, head) in Head::ALL.into_iter().enumerate() {
            let mut arrow = element(Kind::Arrow, 0., index as f32 * 20., 100., 0.);
            arrow.start_head = Some(head);
            arrow.end_head = None;
            arrows.push(arrow);
        }
        let saved = save(&arrows, measure);
        let value: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(value["elements"][2]["startArrowhead"], "triangle");
        assert_eq!(value["elements"][13]["startArrowhead"], "cardinality_zero_or_many");
        assert_eq!(value["elements"][0]["endArrowhead"], Value::Null);
        assert_eq!(load(&saved).unwrap().elements, arrows);
        // 旧版本的名字
        let old = r##"{"type":"excalidraw","elements":[
            {"id":"a","type":"arrow","x":0,"y":0,"points":[[0,0],[80,0]],"startArrowhead":"dot","endArrowhead":"crowfoot_many"},
            {"id":"b","type":"arrow","x":0,"y":0,"points":[[0,0],[80,0]],"startArrowhead":"something_new","endArrowhead":null}
        ]}"##;
        let loaded = load(old).unwrap().elements;
        assert_eq!((loaded[0].start_head, loaded[0].end_head), (Some(Head::Circle), Some(Head::Many)));
        assert_eq!((loaded[1].start_head, loaded[1].end_head), (Some(Head::Arrow), None));
    }

    #[test]
    fn frames_from_older_files_stay_solid() {
        let content = r##"{"type":"excalidraw","elements":[
            {"id":"old","type":"frame","x":0,"y":0,"width":300,"height":200,"backgroundColor":"#fff3e0","fillStyle":"hachure"},
            {"id":"new","type":"frame","x":0,"y":0,"width":300,"height":200,"backgroundColor":"#fff3e0","fillStyle":"hachure",
             "customData":{"logeaseFill":true}}
        ]}"##;
        let loaded = load(content).unwrap();
        assert_eq!(loaded.elements[0].style.fill, FillStyle::Solid);
        assert_eq!(loaded.elements[1].style.fill, FillStyle::Hachure);
    }

    #[test]
    fn other_content_is_rejected() {
        assert!(load("").is_none());
        assert!(load("[1, 2]").is_none());
        assert!(load(r#"{"type":"other","elements":[]}"#).is_none());
        assert!(load(r#"{"type":"excalidraw"}"#).is_none());
    }

    #[test]
    fn broken_points_do_not_make_an_element() {
        let content = r##"{"type":"excalidraw","elements":[
            {"id":"l","type":"line","x":0,"y":0,"points":[]},
            {"id":"m","type":"line","x":0,"y":0,"points":[[0,0],[5,"x"],[7,8]]}
        ]}"##;
        let loaded = load(content).unwrap();
        assert_eq!(loaded.skipped, 1);
        assert_eq!(loaded.elements[0].points, vec![vec2(0., 0.), vec2(7., 8.)]);
    }

    #[test]
    fn unknown_elements_files_and_app_state_survive_round_trip() {
        let content = r##"{"type":"excalidraw","version":2,"elements":[
            {"id":"known","type":"rectangle","x":0,"y":0,"width":80,"height":40},
            {"id":"emb","type":"embeddable","x":10,"y":20,"width":200,"height":150,"link":"https://example.com","fileId":"f-emb"}
        ],"files":{"f-emb":{"id":"f-emb","mimeType":"application/octet-stream","dataURL":"data:text/plain;base64,aGk="}},"appState":{"viewBackgroundColor":"#fefce8","gridSize":20,"customKey":42}}"##;
        let loaded = load(content).unwrap();
        assert_eq!(loaded.elements.len(), 1);
        assert_eq!(loaded.extras.passthrough.len(), 1);
        assert!(loaded.extras.passthrough_files.contains_key("f-emb"));
        let saved = save_compact_with_extras(&loaded.elements, &loaded.extras, measure);
        let reparsed: Value = serde_json::from_str(&saved).unwrap();
        let elems = reparsed["elements"].as_array().unwrap();
        assert!(elems.iter().any(|e| e["id"] == "emb" && e["type"] == "embeddable" && e["link"] == "https://example.com"));
        assert_eq!(reparsed["files"]["f-emb"]["dataURL"], "data:text/plain;base64,aGk=");
        assert_eq!(reparsed["appState"]["viewBackgroundColor"], "#fefce8");
        assert_eq!(reparsed["appState"]["gridSize"], 20);
        assert_eq!(reparsed["appState"]["customKey"], 42);
    }

    /// 打开再保存，返回保存后的元素列表。
    fn reopened(elements: Value) -> Vec<Value> {
        let content = json!({ "type": "excalidraw", "version": 2, "elements": elements, "files": {} }).to_string();
        let loaded = load(&content).unwrap();
        let saved = save_with_extras(&loaded.elements, &loaded.extras, measure);
        serde_json::from_str::<Value>(&saved).unwrap()["elements"].as_array().unwrap().clone()
    }

    fn by_id<'a>(items: &'a [Value], id: &str) -> &'a Value {
        items.iter().find(|item| item["id"] == id).unwrap_or_else(|| panic!("{id} is gone"))
    }

    #[test]
    fn an_image_whose_content_is_missing_is_not_deleted_on_save() {
        let image = json!({ "id": "pic", "type": "image", "x": 1, "y": 2, "width": 30, "height": 40, "fileId": "gone" });
        assert_eq!(by_id(&reopened(json!([image.clone()])), "pic"), &image);
    }

    #[test]
    fn label_alignment_fonts_and_fills_from_excalidraw_survive() {
        let items = reopened(json!([
            { "id": "box", "type": "rectangle", "x": 10, "y": 20, "width": 200, "height": 100, "fillStyle": "zigzag",
              "boundElements": [{ "type": "text", "id": "words" }] },
            { "id": "words", "type": "text", "x": 15, "y": 25, "width": 40, "height": 25, "text": "hi", "originalText": "hi",
              "containerId": "box", "fontFamily": 8, "fontSize": 20, "textAlign": "left", "verticalAlign": "top", "link": "https://a.b" },
            { "id": "free", "type": "text", "x": 0, "y": 0, "width": 40, "height": 25, "text": "x", "fontFamily": 3, "fontSize": 20 },
        ]));
        assert_eq!(by_id(&items, "box")["fillStyle"], "zigzag");
        assert_eq!(by_id(&items, "free")["fontFamily"], 3);
        let label = items.iter().find(|item| item["containerId"] == "box").unwrap();
        assert_eq!((&label["textAlign"], &label["verticalAlign"]), (&json!("left"), &json!("top")));
        assert_eq!((label["fontFamily"].as_u64(), label["link"].as_str()), (Some(8), Some("https://a.b")));
        // 靠左上时起点也在左上，不是居中的位置
        assert_eq!((label["x"].as_f64(), label["y"].as_f64()), (Some(15.), Some(25.)));
    }

    #[test]
    fn changing_font_or_fill_in_plume_wins_over_the_kept_one() {
        let content = json!({ "type": "excalidraw", "elements": [
            { "id": "free", "type": "text", "x": 0, "y": 0, "width": 40, "height": 25, "text": "x", "fontFamily": 3, "fontSize": 20 },
            { "id": "box", "type": "rectangle", "x": 0, "y": 0, "width": 20, "height": 10, "fillStyle": "zigzag" },
        ] }).to_string();
        let mut loaded = load(&content).unwrap();
        loaded.elements[0].style.font = Font::Hand;
        loaded.elements[1].style.fill = FillStyle::Solid;
        let saved: Value = serde_json::from_str(&save_with_extras(&loaded.elements, &loaded.extras, measure)).unwrap();
        assert_eq!(saved["elements"][0]["fontFamily"], 5);
        assert_eq!(saved["elements"][1]["fillStyle"], "solid");
    }
}
