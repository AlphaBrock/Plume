//! 白板工具 `draw_board`、`read_board` 的公共部分（不依赖 GPUI）：读参数、画图和检查、决定写到文档哪里、
//! 把画布列成清单。无界面模式和 Plume 窗口都用这里的实现，写入走和 `edit_doc` 一样的拼接。
//!
//! 画图和出 PNG 比较慢（几十到几百毫秒），窗口里放到后台线程，见 [`BoardJob`]。

use serde_json::{Map, Value, json};

use super::doc_ops::{self, BlockEdit, Layout, Splice};
use super::tools::{Args, ToolError, block_ref};
use crate::markdown::richtext::RichBlock;
use crate::whiteboard::core::model::Element;
use crate::whiteboard::figure::{self, Board, Look, Palette, Recipe, Source, check, describe};
use crate::whiteboard::render::picture::encode_base64;

/// 工具结果里放图片的键：协议层取出来变成图片内容，不混在 JSON 文字里
pub(crate) const IMAGE_KEY: &str = "__image";

/// 源码最长多少字节
const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// 一篇文档里有多块白板时，每块列出前几段文字
const SAMPLE_TEXTS: usize = 5;

/// 新图写到哪里
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// 文末，或某个标题那一节的末尾
    End(Option<String>),
    Before(String),
    After(String),
    Replace(String),
}

pub(crate) struct DrawArgs {
    recipe: Recipe,
    /// 参数里写明了样式；没写时重画沿用原来那张图的
    look_given: bool,
    place: Place,
    column_mm: f32,
    image: bool,
}

fn column_arg(args: &Args) -> Result<f32, ToolError> {
    match args.opt_usize("column_mm")? {
        None => Ok(check::SINGLE_COLUMN),
        Some(mm @ 30..=1000) => Ok(mm as f32),
        Some(_) => Err(ToolError::invalid("`column_mm` must be between 30 and 1000")),
    }
}

fn choice<T: Default>(args: &Args, key: &str, parse: fn(&str) -> Option<T>, allowed: &str) -> Result<T, ToolError> {
    match args.opt_str(key)? {
        None => Ok(T::default()),
        Some(name) => parse(name).ok_or_else(|| ToolError::invalid(format!("`{key}` must be one of {allowed}"))),
    }
}

/// 有的客户端把对象写成一段 JSON 文字传过来
fn unwrapped(figure: &Value) -> Result<Value, ToolError> {
    match figure {
        Value::String(text) => serde_json::from_str(text).map_err(|err| ToolError::invalid(format!("`figure` is not valid JSON: {err}"))),
        other => Ok(other.clone()),
    }
}

pub(crate) fn draw_args(args: &Args) -> Result<DrawArgs, ToolError> {
    let source = match (args.opt_str("mermaid")?, args.get("figure")) {
        (Some(_), Some(_)) => return Err(ToolError::invalid("Use either `mermaid` or `figure`, not both")),
        (Some(mermaid), None) => Source::Mermaid(mermaid.replace("\r\n", "\n").trim_matches('\n').to_string()),
        (None, Some(figure)) => Source::Figure(unwrapped(figure)?),
        (None, None) => return Err(ToolError::invalid("`mermaid` (string) or `figure` (object) is required")),
    };
    let size = match &source {
        Source::Mermaid(mermaid) => mermaid.len(),
        Source::Figure(figure) => figure.to_string().len(),
    };
    if size > MAX_SOURCE_BYTES {
        return Err(ToolError::new("too_large", "The figure source is longer than 64 KB; split the figure"));
    }
    let block = args.opt_str("ref")?.map(str::to_string);
    let heading = args.opt_str("after_heading")?.map(str::to_string);
    let place = match (args.opt_str("position")?, block, heading) {
        (_, Some(_), Some(_)) => return Err(ToolError::invalid("Use either `ref` or `after_heading`, not both")),
        (None, None, heading) => Place::End(heading),
        (Some(_), None, _) => return Err(ToolError::invalid("`position` needs a `ref`")),
        (None | Some("after"), Some(r), _) => Place::After(r),
        (Some("before"), Some(r), _) => Place::Before(r),
        (Some("replace"), Some(r), _) => Place::Replace(r),
        _ => return Err(ToolError::invalid("`position` must be \"after\", \"before\" or \"replace\"")),
    };
    Ok(DrawArgs {
        recipe: Recipe {
            source,
            palette: choice(args, "palette", Palette::parse, "\"soft\", \"colorblind\", \"gray\"")?,
            look: choice(args, "look", Look::parse, "\"paper\", \"hand\"")?,
        },
        look_given: args.opt_str("look")?.is_some(),
        place,
        column_mm: column_arg(args)?,
        image: args.opt_bool("image")?.unwrap_or(true),
    })
}

impl DrawArgs {
    /// 画之前要先看一眼文档里原来那张图
    pub(crate) fn needs_old_look(&self) -> bool {
        !self.look_given && matches!(self.place, Place::Replace(_))
    }

    /// 重画时没写样式：沿用原来那张图现在的样式，用户切换过的不会被换回去。找不到原图的错误留到写入时报
    pub(crate) fn keep_old_look(&mut self, layout: &Layout<'_>, norm: &str) {
        if let Place::Replace(r) = &self.place
            && self.needs_old_look()
            && let Ok(index) = layout.resolve_ref(norm, r)
            && let Some(recipe) = whiteboard_code(&layout.doc.blocks[index]).and_then(Board::read).and_then(|board| board.recipe)
        {
            self.recipe.look = recipe.look;
        }
    }
}

/// 检查结果、印刷大小和图片
fn report(elements: &[&Element], column_mm: f32, image: bool) -> Map<String, Value> {
    let mut out = Map::new();
    let column_mm = check::page_width(elements).unwrap_or(column_mm);
    let mut checks = check::issues(elements);
    checks.extend(check::print_issues(elements, column_mm));
    out.insert("checks".into(), json!(checks));
    let round = |value: f32| (f64::from(value) * 10.).round() / 10.;
    if let Some(print) = check::print(elements, column_mm) {
        out.insert(
            "print".into(),
            json!({
                "column_mm": column_mm.round() as u32,
                "width_mm": round(print.width_mm),
                "height_mm": round(print.height_mm),
                "smallest_text_pt": print.smallest_text_pt.map(round),
            }),
        );
    }
    if image && let Some(png) = figure::preview_png(elements) {
        out.insert(IMAGE_KEY.into(), json!({ "mimeType": "image/png", "data": encode_base64(&png) }));
    }
    out
}

/// 画好、还没写进文档的图
pub(crate) struct Drawn {
    recipe: Recipe,
    elements: Vec<Element>,
    place: Place,
    report: Map<String, Value>,
}

/// 排版、检查、出图（慢）
pub(crate) fn draw(args: DrawArgs) -> Result<Drawn, ToolError> {
    let elements = figure::compile(&args.recipe).map_err(|err| {
        ToolError::invalid(match args.recipe.source {
            Source::Mermaid(_) => format!("Plume could not draw this Mermaid diagram: {err}"),
            Source::Figure(_) => format!("Plume could not draw this figure: {err}"),
        })
    })?;
    let refs: Vec<&Element> = elements.iter().collect();
    let report = report(&refs, args.column_mm, args.image);
    Ok(Drawn { recipe: args.recipe, elements, place: args.place, report })
}

fn fence(json: &str) -> String {
    format!("```excalidraw\n{json}\n```")
}

fn whiteboard_code(block: &RichBlock) -> Option<&str> {
    match block {
        RichBlock::CodeBlock { code, .. } if block.is_whiteboard() => Some(code),
        _ => None,
    }
}

impl Drawn {
    /// 换算成对文档的拼接。要换掉的图用户手改过时拒绝。
    pub(crate) fn splices(&self, layout: &Layout<'_>, norm: &str) -> Result<Vec<Splice>, ToolError> {
        let fresh = || fence(&figure::scene(&self.recipe, &self.elements, None));
        let edit = match &self.place {
            Place::End(heading) => return Ok(vec![doc_ops::append_splice(layout, norm, &fresh(), heading.as_deref())?]),
            Place::Before(r) => BlockEdit::InsertBefore { r: r.clone(), markdown: fresh() },
            Place::After(r) => BlockEdit::InsertAfter { r: r.clone(), markdown: fresh() },
            Place::Replace(r) => {
                let index = layout.resolve_ref(norm, r)?;
                let code = whiteboard_code(&layout.doc.blocks[index])
                    .ok_or_else(|| ToolError::invalid(format!("Block `{r}` is not a whiteboard; use `position: \"after\"` to insert the figure next to it")))?;
                let old = Board::read(code).filter(Board::replaceable).ok_or_else(|| {
                    ToolError::new(
                        "edited_by_user",
                        "This whiteboard contains the user's own drawing or manual edits, so it was not replaced. Insert the new \
                         figure next to it with `position: \"after\"` and let the user choose, or ask the user what to do.",
                    )
                })?;
                BlockEdit::Replace { r: r.clone(), markdown: fence(&figure::scene(&self.recipe, &self.elements, Some(&old))) }
            }
        };
        doc_ops::block_edits_to_splices(layout, norm, &[edit])
    }

    /// 写好之后的工具结果：`out` 是和 `edit_doc` 一样的修改摘要，这里换成图的块引用、检查结果和图片
    pub(crate) fn finish(self, out: &mut Value) {
        let Some(out) = out.as_object_mut() else { return };
        // 摘要里的正文是一大段场景 JSON，AI 用不上
        let changed = out.remove("changed_blocks");
        let blocks = changed.as_ref().and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let is_board = |block: &&Value| block["markdown"].as_str().is_some_and(|text| text.contains("```excalidraw"));
        let written = blocks.iter().find(is_board).map(|block| block["ref"].clone());
        let kept = || match &self.place {
            Place::Replace(r) => Some(json!(r)),
            _ => None,
        };
        if let Some(r) = written.or_else(kept) {
            out.insert("ref".into(), r);
        }
        out.extend(self.report);
    }
}

/// `read_board` 找到的东西
pub(crate) enum Found {
    One { r: String, code: String },
    /// 没说要哪一块，文档里又不止一块（或者没有）：列出来让 AI 选
    Several(Value),
}

pub(crate) struct ReadBoardArgs {
    column_mm: f32,
    image: bool,
}

pub(crate) fn read_board_args(args: &Args) -> Result<ReadBoardArgs, ToolError> {
    Ok(ReadBoardArgs { column_mm: column_arg(args)?, image: args.opt_bool("image")?.unwrap_or(true) })
}

/// 在文档里找要读的那块白板
pub(crate) fn find(layout: &Layout<'_>, norm: &str, r: Option<&str>) -> Result<Found, ToolError> {
    let blocks = &layout.doc.blocks;
    let one = |index: usize, code: &str| Found::One { r: block_ref(index, &blocks[index]), code: code.to_string() };
    if let Some(r) = r {
        let index = layout.resolve_ref(norm, r)?;
        let code = whiteboard_code(&blocks[index])
            .ok_or_else(|| ToolError::invalid(format!("Block `{r}` is not a whiteboard; call read_board without `ref` to list them")))?;
        return Ok(one(index, code));
    }
    let boards: Vec<(usize, &str)> =
        blocks.iter().enumerate().filter_map(|(index, block)| Some((index, whiteboard_code(block)?))).collect();
    if let [(index, code)] = boards[..] {
        return Ok(one(index, code));
    }
    let list: Vec<Value> = boards
        .iter()
        .map(|(index, code)| {
            let mut item = json!({ "ref": block_ref(*index, &blocks[*index]) });
            match Board::read(code) {
                Some(board) => {
                    item["elements"] = json!(board.elements.len());
                    let texts = board.elements.iter().filter(|element| !element.text.trim().is_empty());
                    item["texts"] = json!(texts.take(SAMPLE_TEXTS).map(|element| doc_ops::truncate(&element.text, 40)).collect::<Vec<_>>());
                }
                None => item["error"] = json!("unreadable"),
            }
            item
        })
        .collect();
    let note = if list.is_empty() {
        "This document has no whiteboard blocks. Use draw_board to add a figure."
    } else {
        "This document has several whiteboards; pass the `ref` of the one to read."
    };
    Ok(Found::Several(json!({ "boards": list, "note": note })))
}

/// 读一块白板：清单、来历、检查结果和图片（慢）。`meta` 里的字段原样带上。
pub(crate) fn read(found: Found, args: &ReadBoardArgs, meta: &Value) -> Result<Value, ToolError> {
    let mut out = meta.as_object().cloned().unwrap_or_default();
    match found {
        Found::Several(Value::Object(list)) => out.extend(list),
        Found::Several(_) => {}
        Found::One { r, code } => {
            let board = Board::read(&code)
                .ok_or_else(|| ToolError::new("unsupported_file", "The data of this whiteboard is damaged and cannot be read"))?;
            out.insert("ref".into(), json!(r));
            // 能不能用 draw_board 整张重画
            out.insert("replaceable".into(), json!(board.replaceable()));
            if let Some(recipe) = &board.recipe {
                match &recipe.source {
                    Source::Mermaid(mermaid) => out.insert("mermaid".into(), json!(mermaid)),
                    Source::Figure(figure) => out.insert("figure".into(), figure.clone()),
                };
                out.insert("palette".into(), json!(recipe.palette.name()));
                out.insert("look".into(), json!(recipe.look.name()));
                out.insert("edited_by_user".into(), json!(board.edited));
            }
            out.extend(describe::outline(&board.elements));
            if !board.extras.passthrough.is_empty() {
                out.insert("unsupported_elements".into(), json!(board.extras.passthrough.len()));
            }
            out.extend(report(&board.drawn(), args.column_mm, args.image));
        }
    }
    Ok(Value::Object(out))
}

/// 窗口里放到后台线程做的部分
pub(crate) enum BoardJob {
    Draw(DrawArgs),
    Read { found: Found, args: ReadBoardArgs, meta: Value },
}

pub(crate) enum BoardDone {
    Drawn(Box<Drawn>),
    Read(Value),
}

impl BoardJob {
    pub(crate) fn execute(self) -> Result<BoardDone, ToolError> {
        match self {
            Self::Draw(args) => draw(args).map(|drawn| BoardDone::Drawn(Box::new(drawn))),
            Self::Read { found, args, meta } => read(found, &args, &meta).map(BoardDone::Read),
        }
    }
}

#[cfg(test)]
mod tests;
