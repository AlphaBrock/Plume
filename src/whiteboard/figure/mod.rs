//! 科研图：AI 写 Mermaid（模型架构图、实验流程图）或者科研图描述（通路图、机制图、分面板的图），
//! 这里排版成画布上能继续编辑的元素。
//! - `spec.rs`：科研图描述，位置写在网格上
//! - `edit.rs`：按元素 id 局部修改，用户手画的也能改
//! - `look.rs`：论文样式和手绘样式，按输入、处理、重点、输出上色的几套配色
//! - `check.rs`：自动检查重叠、文字溢出、连线穿过形状、印刷字号
//! - `paper.rs`：画框的毫米宽度、印出来的字号，和导出时的一页
//! - `describe.rs`：把画布列成精简清单（元素、连接关系、文字）给 AI 读
//!
//! 画好的图在 `appState` 里记着源码和画完时的指纹：指纹对得上就是用户没动过，可以整张重画；
//! 对不上就是用户手改过，不能盖掉。整张切换论文、手绘样式不算手改，存盘时由 [`Untouched`] 更新来历；
//! AI 自己局部改过的也不算，来历里记一笔 `adjusted`。坐标、量字、连线都由这里完成，AI 不写坐标。
//!
//! AI 对一块白板的每种写法都是一个 [`Revision`]，文档里的和正在画布上打开的走同一个 [`revise`]。

pub mod check;
pub mod describe;
pub mod edit;
pub mod look;
pub mod paper;
pub mod spec;

use std::fmt::Write as _;

use serde_json::{Map, Value, json};

use crate::whiteboard::codec::file::{self, SceneExtras};
use crate::whiteboard::codec::export::encode_png;
use crate::whiteboard::core::model::{Element, Head, Kind, Vec2, vec2};
use crate::whiteboard::interaction::editor::Editor;
use crate::whiteboard::{mermaid, render};

pub use look::{Look, Palette};

/// `appState` 里记图的来历用的键
const STAMP: &str = "plumeFigure";
/// 给 AI 看的图最长的边多少像素：再大客户端也会自己缩小
const PREVIEW_EDGE: f32 = 1568.;
/// 小图最多放大多少倍
const PREVIEW_SCALE: f32 = 2.;
/// 给 AI 看的图最多多少字节；超过就缩小重画
const PREVIEW_BYTES: usize = 2 * 1024 * 1024;

/// AI 写的是什么
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Mermaid(String),
    /// 科研图描述，见 `spec.rs`
    Figure(Value),
}

/// 一张图是怎么画出来的
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recipe {
    pub source: Source,
    pub palette: Palette,
    pub look: Look,
}

/// 读出来的一块白板
#[derive(Clone)]
pub struct Board {
    pub elements: Vec<Element>,
    pub extras: SceneExtras,
    /// 由 [`compile`] 画出来的图才有
    pub recipe: Option<Recipe>,
    /// 画完之后用户改过（加评论、整张切换样式、AI 的局部修改不算）
    pub edited: bool,
    /// 画完之后 AI 局部改过：照源码重画会丢掉那些修改
    pub adjusted: bool,
}

impl Board {
    /// 空的围栏块当作空白板；内容坏了是 None
    pub fn read(source: &str) -> Option<Self> {
        if source.trim().is_empty() {
            return Some(Self::of(Vec::new(), SceneExtras::default()));
        }
        let loaded = file::load(source.trim())?;
        Some(Self::of(loaded.elements, loaded.extras))
    }

    /// `elements`、`extras` 是从文件里读出来的，或者画布上现在的
    pub fn of(elements: Vec<Element>, extras: SceneExtras) -> Self {
        let stamp = extras.app_state.as_ref().and_then(|state| state.get(STAMP));
        let text = |key: &str| stamp.and_then(|stamp| stamp.get(key)).and_then(Value::as_str);
        let figure = || stamp.and_then(|stamp| stamp.get("figure")).cloned().map(Source::Figure);
        let source = text("mermaid").map(|mermaid| Source::Mermaid(mermaid.to_string())).or_else(figure);
        let recipe = source.map(|source| Recipe {
            source,
            palette: text("palette").and_then(Palette::parse).unwrap_or_default(),
            look: text("look").and_then(Look::parse).unwrap_or_default(),
        });
        let edited = recipe.is_some()
            && (!extras.passthrough.is_empty() || text("fingerprint") != Some(fingerprint(&elements).as_str()));
        let adjusted = stamp.and_then(|stamp| stamp.get("adjusted")).is_some_and(|value| value == true);
        Self { elements, extras, recipe, edited, adjusted }
    }

    /// 做一次 AI 的修改。做不了时说明为什么。
    pub fn revise(&self, revision: &Revision) -> Result<(Self, Revised), String> {
        let mut editor = Editor::new(render::measure, 1);
        editor.restore(self.elements.clone());
        let done = revise(&mut editor, revision, self.palette(), vec2(0., 0.))?;
        let mut extras = self.extras.clone();
        restamp(&mut extras, revision, self, &editor.elements);
        // 存盘再读回来的样子：指纹是照它算的
        let board = Self { elements: editor.elements, extras, ..self.clone() };
        Ok((Self::read(&board.to_json()).unwrap_or(board), done))
    }

    pub fn palette(&self) -> Palette {
        self.recipe.as_ref().map(|recipe| recipe.palette).unwrap_or_default()
    }

    /// 写进文档的场景 JSON
    pub fn to_json(&self) -> String {
        file::save_compact_with_extras(&self.elements, &self.extras, render::measure)
    }

    pub fn is_empty(&self) -> bool {
        self.elements.is_empty() && self.extras.passthrough.is_empty()
    }

    /// 整张重画会不会盖掉用户画的东西
    pub fn replaceable(&self) -> bool {
        self.is_empty() || (self.recipe.is_some() && !self.edited)
    }

    /// 除了评论之外的元素
    pub fn drawn(&self) -> Vec<&Element> {
        self.elements.iter().filter(|element| element.kind != Kind::Comment).collect()
    }
}

/// 第一行正文写的是哪种图
fn diagram_type(source: &str) -> String {
    let (body, _) = mermaid::split_config(source);
    let line = body.lines().map(str::trim).find(|line| !line.is_empty() && !line.starts_with("%%")).unwrap_or_default();
    line.split(|c: char| c.is_whitespace() || c == ';' || c == ':').next().unwrap_or_default().to_string()
}

/// 图里可以直接用 `:::input`、`:::process`、`:::emphasis`、`:::output` 上色；自己写了同名 classDef 的以自己的为准。
fn with_roles(source: &str, kind: &str, palette: Palette) -> String {
    let mut out = source.trim_end().to_string();
    if !matches!(kind, "flowchart" | "graph" | "flowchart-v2" | "stateDiagram" | "stateDiagram-v2" | "erDiagram") {
        return out;
    }
    let defined = |role: &str| {
        source.lines().filter_map(|line| line.trim().strip_prefix("classDef ")).any(|rest| {
            rest.split_whitespace().next().is_some_and(|names| names.split(',').any(|name| name == role))
        })
    };
    for (role, fill, stroke) in palette.roles() {
        if !defined(role) {
            let _ = write!(out, "\nclassDef {role} fill:{fill},stroke:{stroke},color:#1e1e1e");
        }
    }
    out
}

/// 排成画布元素，并经过编辑器同一套连线、画框对齐，打开画布时不会再动一次。
pub fn compile(recipe: &Recipe) -> Result<Vec<Element>, String> {
    let mermaid = match &recipe.source {
        Source::Mermaid(mermaid) => mermaid,
        Source::Figure(figure) => return spec::compile(figure, recipe.palette, recipe.look),
    };
    let kind = diagram_type(mermaid);
    let diagram = mermaid::render(&with_roles(mermaid, &kind, recipe.palette))?;
    let mut elements = mermaid::lay_out(&diagram, recipe.look.style())?;
    if elements.is_empty() {
        return Err("the diagram is empty".into());
    }
    if elements.iter().all(|element| element.kind == Kind::Image) {
        return Err(format!(
            "`{kind}` diagrams cannot be turned into editable shapes. Use flowchart, stateDiagram-v2, classDiagram, erDiagram, sequenceDiagram, gantt, quadrantChart or timeline."
        ));
    }
    // 流程图、状态图的箭头只表示方向，论文里用实心三角；类图、时序图的箭头样子本身有含义，不动
    if recipe.look == Look::Paper && matches!(kind.as_str(), "flowchart" | "graph" | "flowchart-v2" | "stateDiagram" | "stateDiagram-v2") {
        for head in elements.iter_mut().flat_map(|element| [&mut element.start_head, &mut element.end_head]) {
            if *head == Some(Head::Arrow) {
                *head = Some(Head::Triangle);
            }
        }
    }
    Ok(aligned(elements))
}

/// 经过一遍编辑器打开画布时的对齐
fn aligned(elements: Vec<Element>) -> Vec<Element> {
    let mut editor = Editor::new(render::measure, 1);
    editor.restore(elements);
    editor.elements
}

/// 画好的图连同来历写成场景 JSON，给文档里的新图用。
pub fn scene(recipe: &Recipe, elements: &[Element]) -> String {
    let mut extras = SceneExtras::default();
    set_stamp(&mut extras, Value::Object(stamp_of(recipe, elements)));
    file::save_compact_with_extras(elements, &extras, render::measure)
}

/// AI 对一块白板的一次写入
#[derive(Clone, Debug)]
pub enum Revision {
    /// 整张换成新画的图，评论留着
    Replace { recipe: Recipe, elements: Vec<Element> },
    /// 新画的图放在旁边的空地上
    Add { recipe: Recipe, elements: Vec<Element> },
    Edit(edit::Edit),
}

/// 写入之后 AI 要知道的
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Revised {
    pub edited: edit::Edited,
    /// 和画布上重名、换成了新 id 的：（写的，现在的）
    pub renamed: Vec<(String, String)>,
}

/// 在编辑器里做一次写入，算一步撤销；做不了时画布不变。`viewport` 是画布区域的大小。
pub fn revise(editor: &mut Editor, revision: &Revision, palette: Palette, viewport: Vec2) -> Result<Revised, String> {
    match revision {
        Revision::Replace { elements, .. } => {
            editor.revise(|editor| {
                let comments: Vec<Element> = editor.elements.iter().filter(|element| element.kind == Kind::Comment).cloned().collect();
                editor.elements = elements.clone();
                // 评论贴着的形状没有了，就留在原来的位置上
                editor.elements.extend(comments);
                Ok(())
            })?;
            Ok(Revised::default())
        }
        Revision::Add { elements, .. } => Ok(Revised { renamed: editor.insert_in_view(elements.clone(), viewport), ..Revised::default() }),
        Revision::Edit(edit) => Ok(Revised { edited: edit::apply(editor, edit, palette)?, ..Revised::default() }),
    }
}

/// 写入之后更新来历，返回现在是不是一张没被用户改过的图。`before` 是写入之前的白板。
/// 用户手改过的图来历不动，照旧算手改过。
pub fn restamp(extras: &mut SceneExtras, revision: &Revision, before: &Board, elements: &[Element]) -> bool {
    let stamp = match revision {
        Revision::Replace { recipe, .. } => Some(stamp_of(recipe, elements)),
        Revision::Add { recipe, .. } if before.is_empty() => Some(stamp_of(recipe, elements)),
        Revision::Add { .. } | Revision::Edit(_) => before.recipe.as_ref().filter(|_| !before.edited).map(|recipe| {
            let mut recipe = recipe.clone();
            if let Revision::Edit(edit) = revision {
                recipe.palette = edit.palette.unwrap_or(recipe.palette);
                recipe.look = edit.look.unwrap_or(recipe.look);
            }
            let mut stamp = stamp_of(&recipe, elements);
            stamp.insert("adjusted".into(), json!(true));
            stamp
        }),
    };
    let Some(stamp) = stamp else { return false };
    set_stamp(extras, Value::Object(stamp));
    true
}

fn set_stamp(extras: &mut SceneExtras, stamp: Value) {
    let state = extras.app_state.get_or_insert_with(|| json!({ "viewBackgroundColor": "#ffffff", "gridSize": null }));
    if let Some(state) = state.as_object_mut() {
        state.insert(STAMP.into(), stamp);
    }
}

fn stamp_of(recipe: &Recipe, elements: &[Element]) -> Map<String, Value> {
    // 指纹按存盘再读回来的样子算，和以后核对时看到的是同一份
    let saved = file::save_compact_with_extras(elements, &SceneExtras::default(), render::measure);
    let print = file::load(&saved).map(|loaded| fingerprint(&loaded.elements)).unwrap_or_default();
    let mut stamp = Map::new();
    match &recipe.source {
        Source::Mermaid(mermaid) => stamp.insert("mermaid".into(), json!(mermaid)),
        Source::Figure(figure) => stamp.insert("figure".into(), figure.clone()),
    };
    for (key, text) in [("palette", recipe.palette.name()), ("look", recipe.look.name()), ("fingerprint", print.as_str())] {
        stamp.insert(key.into(), json!(text));
    }
    stamp
}

/// 打开画布时还没被用户改过的图。存盘时拿它核对：只整张切换过论文、手绘样式的话，把来历改成现在的样子，
/// 仍算没改过；别的改动（包括只换了其中几个元素）不动来历，照旧算用户改过。
/// 画布打开时 AI 又改过的，改一次多记一份：用户撤销回去，来历也要跟着回去。
pub struct Untouched {
    elements: Vec<Element>,
    look: Look,
    stamp: Value,
}

impl Untouched {
    /// `elements`、`extras` 是刚从文档里读出来的。不是画出来的图、已经改过的图是 None
    pub fn of(elements: &[Element], extras: &SceneExtras) -> Option<Self> {
        let stamp = extras.app_state.as_ref()?.get(STAMP)?;
        if !extras.passthrough.is_empty() || stamp.get("fingerprint")?.as_str()? != fingerprint(elements) {
            return None;
        }
        Self::stamped(elements, extras)
    }

    /// 刚由 [`restamp`] 写好来历的图，不用再核对
    pub fn stamped(elements: &[Element], extras: &SceneExtras) -> Option<Self> {
        let stamp = extras.app_state.as_ref()?.get(STAMP)?.clone();
        let look = stamp.get("look").and_then(Value::as_str).and_then(Look::parse).unwrap_or_default();
        Some(Self { elements: elements.to_vec(), look, stamp })
    }

    /// `elements` 是要存的内容。还是这张图就把来历写进 `extras`，返回真。
    pub fn keep_stamp(&self, elements: &[Element], extras: &mut SceneExtras) -> bool {
        let now = fingerprint(elements);
        if now == fingerprint(&self.elements) {
            set_stamp(extras, self.stamp.clone());
            return true;
        }
        // 照着点一遍按钮，结果一模一样才算。切过去再切回来时，为手写体撑高的形状不会缩回去，所以两种都要比
        let mut editor = Editor::new(render::measure, 1);
        editor.restore(self.elements.clone());
        let same = [self.look.other(), self.look].into_iter().find(|look| {
            editor.set_look(*look);
            fingerprint(&editor.elements) == now
        });
        let Some(look) = same else { return false };
        let Some(loaded) = file::load(&file::save_compact_with_extras(elements, &SceneExtras::default(), render::measure)) else { return false };
        let mut stamp = self.stamp.clone();
        stamp["look"] = json!(look.name());
        stamp["fingerprint"] = json!(fingerprint(&loaded.elements));
        set_stamp(extras, stamp);
        true
    }
}

/// 画面内容的指纹，评论不算。坐标取整到 1：存取和对齐的零头不算改动。
/// 单独的文字不算宽高：换一台电脑、换了字体，量出来的宽度不一样。
fn fingerprint(elements: &[Element]) -> String {
    let mut text = String::new();
    for e in elements.iter().filter(|element| element.kind != Kind::Comment) {
        let style = &e.style;
        let size = if e.kind == Kind::Text { (0., 0.) } else { (e.width.round(), e.height.round()) };
        let bind = |bind: &Option<crate::whiteboard::core::model::Bind>| bind.as_ref().map(|bind| bind.id.clone());
        let points: Vec<_> = e.points.iter().map(|point| (point.x.round() as i64, point.y.round() as i64)).collect();
        let _ = writeln!(
            text,
            "{:?}",
            (
                (&e.id, e.kind, e.x.round() as i64, e.y.round() as i64, size.0 as i64, size.1 as i64, (e.angle * 100.).round() as i64),
                (&e.text, e.text_color, style.stroke, style.background, style.fill, (style.stroke_width * 10.).round() as i64),
                (style.stroke_style, style.roughness, style.round, style.opacity, (style.font_size * 10.).round() as i64, style.font),
                (points, bind(&e.start_bind), bind(&e.end_bind), e.start_head, e.end_head),
                (&e.frame, &e.groups, e.locked, e.flip, e.picture.as_ref().map(|picture| &picture.id)),
            )
        );
        // 只有特别的形状才写，以前画的图指纹不变
        if let Some(form) = e.form() {
            let _ = writeln!(text, "{}", form.name());
        }
        if let Some(mm) = paper::width(e) {
            let _ = writeln!(text, "{mm:.1} mm");
        }
    }
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    format!("{hash:016x}")
}

/// 给 AI 看的 PNG：白底，长边收进 [`PREVIEW_EDGE`]。空画布是 None。
pub fn preview_png(elements: &[&Element]) -> Option<Vec<u8>> {
    let area = render::export_area(elements)?;
    let mut scale = (PREVIEW_EDGE / area.w.max(area.h).max(1.)).min(PREVIEW_SCALE);
    let mut renderer = render::Renderer::default();
    for _ in 0..4 {
        let png = encode_png(&render::export(&mut renderer, elements, scale, true)?).ok()?;
        if png.len() <= PREVIEW_BYTES {
            return Some(png);
        }
        scale *= 0.6;
    }
    None
}

#[cfg(test)]
mod tests;
