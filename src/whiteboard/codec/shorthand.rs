//! Excalidraw 的简写格式：手写或由 AI 生成的场景常用，官方库显示前会先补全，文件里直接写也很常见。
//! 读入前把能补的补成标准写法；标准文件里没有这些写法，原样不动。
//!
//! 认得的简写：
//! - 形状和连线上的字直接写成 `label: { text, fontSize, … }`，也可以只写一段文字。
//! - 连线两头写成 `start: { id }`、`end: { id }`。
//! - 连线只写了宽高、没写经过的点。
//! - 没写 id。
//!
//! Excalidraw 的 AI 工具还会夹带移动镜头的指令（`cameraUpdate`），它不是画上的东西，读入时去掉。

use std::borrow::Cow;
use std::collections::HashSet;

use serde_json::{Map, Value, json};

fn given<'a>(fields: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    fields.get(name).filter(|value| !value.is_null())
}

fn has_id(fields: &Map<String, Value>) -> bool {
    fields.get("id").and_then(Value::as_str).is_some()
}

/// 是不是移动镜头的指令。
pub(super) fn is_camera(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("cameraUpdate")
}

/// 给没写 id 的元素起名：按它在文件里的次序，同一份内容每次读出来都一样，也不和已有的重复。
pub(super) struct Ids<'a>(HashSet<&'a str>);

impl<'a> Ids<'a> {
    pub(super) fn of(items: &'a [Value]) -> Self {
        Self(items.iter().filter_map(|item| item.get("id")?.as_str()).collect())
    }

    fn name(&self, index: usize) -> String {
        let mut name = format!("element-{index}");
        while self.0.contains(name.as_str()) {
            name.push('-');
        }
        name
    }
}

/// 补全一个元素。没有用到简写时不复制，直接用原来的。
pub(super) fn complete<'v>(item: &'v Value, index: usize, ids: &Ids) -> Cow<'v, Value> {
    let Some(fields) = item.as_object() else {
        return Cow::Borrowed(item);
    };
    let mut added = Map::new();
    if !has_id(fields) {
        added.insert("id".into(), ids.name(index).into());
    }
    if matches!(fields.get("type").and_then(Value::as_str), Some("line" | "arrow")) {
        let size = |name: &str| fields.get(name).and_then(Value::as_f64).unwrap_or(0.);
        let (width, height) = (size("width"), size("height"));
        let drawn = given(fields, "points").is_some_and(|points| *points != json!([]));
        if !drawn && (width != 0. || height != 0.) {
            added.insert("points".into(), json!([[0, 0], [width, height]]));
        }
        for (short, full) in [("start", "startBinding"), ("end", "endBinding")] {
            if given(fields, full).is_none()
                && let Some(id) = given(fields, short).and_then(|end| end.get("id")?.as_str())
            {
                added.insert(full.into(), json!({ "elementId": id }));
            }
        }
    }
    if added.is_empty() {
        return Cow::Borrowed(item);
    }
    let mut fields = fields.clone();
    fields.extend(added);
    Cow::Owned(fields.into())
}

/// 直接写在形状或连线里的字，换成绑在它上面的文字元素。没写颜色和字体时跟着形状走。
pub(super) fn label(item: &Value) -> Option<Value> {
    let fields = item.as_object()?;
    let mut label = match fields.get("label")? {
        Value::String(text) => Map::from_iter([("text".to_string(), json!(text))]),
        Value::Object(label) => label.clone(),
        _ => return None,
    };
    if label.get("text")?.as_str()?.trim().is_empty() {
        return None;
    }
    for name in ["strokeColor", "fontFamily"] {
        if given(&label, name).is_none()
            && let Some(value) = given(fields, name)
        {
            label.insert(name.into(), value.clone());
        }
    }
    label.insert("type".into(), json!("text"));
    label.insert("id".into(), fields.get("id")?.clone());
    label.insert("containerId".into(), fields.get("id")?.clone());
    Some(label.into())
}
