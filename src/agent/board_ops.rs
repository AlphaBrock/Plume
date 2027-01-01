//! 白板工具 `draw_board`、`edit_board`、`read_board` 的公共部分（不依赖 GPUI）：读参数、画图和检查、决定写到文档哪里、
//! 把画布列成清单。无界面模式和 Plume 窗口都用这里的实现，写入走和 `edit_doc` 一样的拼接。
//!
//! 画图和出 PNG 比较慢（几十到几百毫秒），窗口里放到后台线程，见 [`BoardJob`]。白板正在 Plume 里打开着时，
//! 读的是画布上现在的内容，改也改在画布上（`agent_ops.rs`），这里只管画和检查。

use serde_json::{Map, Value, json};

use super::doc_ops::{self, BlockEdit, Layout, Splice};
use super::tools::{Args, ToolError, block_ref};
use crate::markdown::richtext::RichBlock;
use crate::whiteboard::core::model::Element;
use crate::whiteboard::figure::edit::Edit;
use crate::whiteboard::figure::{self, Board, Look, Palette, Recipe, Revised, Revision, Source, check, describe};
use crate::whiteboard::render::picture::encode_base64;

/// 工具结果里放图片的键：协议层取出来变成图片内容，不混在 JSON 文字里
pub(crate) const IMAGE_KEY: &str = "__image";

/// 源码最长多少字节
const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// 一篇文档里有多块白板时，每块列出前几段文字
const SAMPLE_TEXTS: usize = 5;

/// `ref` 写这个就是 Plume 里正打开着的白板，还没写进文档的新白板只能这样指
pub(crate) const OPEN_BOARD: &str = "open";

/// 写到哪里
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// 文末，或某个标题那一节的末尾
    End(Option<String>),
    Before(String),
    After(String),
    /// 写在这块白板上：整张重画、放在旁边，或者局部修改
    Onto(String),
}

/// 一块白板的内容：文档里的原文，或者画布上现在的
pub(crate) enum Content {
    Code(String),
    Live(Box<Board>),
}

impl Content {
    fn board(self) -> Result<Board, ToolError> {
        match self {
            Self::Live(board) => Ok(*board),
            Self::Code(code) => {
                Board::read(&code).ok_or_else(|| ToolError::new("unsupported_file", "The data of this whiteboard is damaged and cannot be read"))
            }
        }
    }
}

enum Task {
    /// 新画一张；`look_given`：参数里写明了样式，没写时重画沿用原来那张图的
    Draw { recipe: Recipe, look_given: bool },
    /// 画在已有白板的空地上
    Add { recipe: Recipe, look_given: bool },
    Edit(Edit),
}

/// `draw_board`、`edit_board` 的参数
pub(crate) struct WriteArgs {
    task: Task,
    /// 局部修改时可以不写：文档里只有一块白板
    place: Option<Place>,
    /// 写在已有的白板上时，它现在的内容
    old: Option<Content>,
    /// 这块白板正在画布上打开着
    live: bool,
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

fn choice<T>(args: &Args, key: &str, parse: fn(&str) -> Option<T>, allowed: &str) -> Result<Option<T>, ToolError> {
    let Some(name) = args.opt_str(key)? else { return Ok(None) };
    parse(name).map(Some).ok_or_else(|| ToolError::invalid(format!("`{key}` must be one of {allowed}")))
}

fn palette_arg(args: &Args) -> Result<Option<Palette>, ToolError> {
    choice(args, "palette", Palette::parse, "\"soft\", \"colorblind\", \"gray\"")
}

fn look_arg(args: &Args) -> Result<Option<Look>, ToolError> {
    choice(args, "look", Look::parse, "\"paper\", \"hand\"")
}

/// 有的客户端把对象写成一段 JSON 文字传过来
fn unwrapped(key: &str, value: &Value) -> Result<Value, ToolError> {
    match value {
        Value::String(text) => serde_json::from_str(text).map_err(|err| ToolError::invalid(format!("`{key}` is not valid JSON: {err}"))),
        other => Ok(other.clone()),
    }
}

pub(crate) fn draw_args(args: &Args) -> Result<WriteArgs, ToolError> {
    let source = match (args.opt_str("mermaid")?, args.get("figure")) {
        (Some(_), Some(_)) => return Err(ToolError::invalid("Use either `mermaid` or `figure`, not both")),
        (Some(mermaid), None) => Source::Mermaid(mermaid.replace("\r\n", "\n").trim_matches('\n').to_string()),
        (None, Some(figure)) => Source::Figure(unwrapped("figure", figure)?),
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
    let position = args.opt_str("position")?;
    let place = match (position, block, heading) {
        (_, Some(_), Some(_)) => return Err(ToolError::invalid("Use either `ref` or `after_heading`, not both")),
        (None, None, heading) => Place::End(heading),
        (Some(_), None, _) => return Err(ToolError::invalid("`position` needs a `ref`")),
        (None | Some("after"), Some(r), _) => Place::After(r),
        (Some("before"), Some(r), _) => Place::Before(r),
        (Some("replace" | "add"), Some(r), _) => Place::Onto(r),
        _ => return Err(ToolError::invalid("`position` must be \"after\", \"before\", \"replace\" or \"add\"")),
    };
    let look = look_arg(args)?;
    let recipe = Recipe { source, palette: palette_arg(args)?.unwrap_or_default(), look: look.unwrap_or_default() };
    let look_given = look.is_some();
    let task = if position == Some("add") { Task::Add { recipe, look_given } } else { Task::Draw { recipe, look_given } };
    WriteArgs::new(task, Some(place), args)
}

pub(crate) fn edit_args(args: &Args) -> Result<WriteArgs, ToolError> {
    let changes = match args.get("changes").map(|changes| unwrapped("changes", changes)).transpose()? {
        None => Vec::new(),
        Some(Value::Array(changes)) => changes,
        Some(_) => return Err(ToolError::invalid("`changes` must be a list")),
    };
    if changes.iter().map(|change| change.to_string().len()).sum::<usize>() > MAX_SOURCE_BYTES {
        return Err(ToolError::new("too_large", "`changes` is longer than 64 KB; split the edit"));
    }
    let edit = Edit { changes, palette: palette_arg(args)?, look: look_arg(args)? };
    WriteArgs::new(Task::Edit(edit), args.opt_str("ref")?.map(|r| Place::Onto(r.to_string())), args)
}

impl WriteArgs {
    fn new(task: Task, place: Option<Place>, args: &Args) -> Result<Self, ToolError> {
        let (column_mm, image) = (column_arg(args)?, args.opt_bool("image")?.unwrap_or(true));
        Ok(Self { task, place, old: None, live: false, column_mm, image })
    }

    /// 是不是写在已有的白板上；`Some(None)` 是没说哪一块
    pub(crate) fn board_ref(&self) -> Option<Option<&str>> {
        match &self.place {
            Some(Place::Onto(r)) => Some(Some(r)),
            None => Some(None),
            _ => None,
        }
    }

    /// 写在文档里已有的白板上时，先取出它现在的内容
    pub(crate) fn look_up(&mut self, layout: &Layout<'_>, norm: &str) -> Result<(), ToolError> {
        let Some(r) = self.board_ref() else { return Ok(()) };
        match find(layout, norm, r)? {
            Found::One { r, content } => (self.place, self.old) = (Some(Place::Onto(r)), Some(content)),
            Found::Several(_) => {
                return Err(ToolError::invalid("This document has no whiteboard, or several: call read_board to list them and pass the `ref`"));
            }
        }
        Ok(())
    }

    /// 写在正打开着的画布上
    pub(crate) fn use_canvas(&mut self, board: Board) {
        let r = self.board_ref().flatten().unwrap_or(OPEN_BOARD).to_string();
        (self.place, self.old, self.live) = (Some(Place::Onto(r)), Some(Content::Live(Box::new(board))), true);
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

/// 画好、改好，还没写进文档的
pub(crate) struct Drawn {
    revision: Revision,
    place: Place,
    live: bool,
    report: Map<String, Value>,
    done: Revised,
}

pub(crate) fn edited_by_user() -> ToolError {
    ToolError::new(
        "edited_by_user",
        "This whiteboard contains the user's own drawing or manual edits, so it was not replaced. Change single elements \
         with `edit_board`, insert the new figure next to it with `position: \"after\"` and let the user choose, or ask the \
         user what to do.",
    )
}

/// 排版、检查、出图（慢）
pub(crate) fn draw(args: WriteArgs) -> Result<Drawn, ToolError> {
    let WriteArgs { task, place, old, live, column_mm, image } = args;
    let place = place.ok_or_else(|| ToolError::invalid("`ref` is required"))?;
    let old = old.map(Content::board).transpose()?;
    let compile = |mut recipe: Recipe, look_given: bool| {
        // 没写样式：沿用原来那张图现在的样式，用户切换过的不会被换回去
        if !look_given && let Some(drawn) = old.as_ref().and_then(|old| old.recipe.as_ref()) {
            recipe.look = drawn.look;
        }
        let elements = figure::compile(&recipe).map_err(|err| {
            ToolError::invalid(match recipe.source {
                Source::Mermaid(_) => format!("Plume could not draw this Mermaid diagram: {err}"),
                Source::Figure(_) => format!("Plume could not draw this figure: {err}"),
            })
        })?;
        Ok((recipe, elements))
    };
    let revision = match task {
        Task::Draw { recipe, look_given } => {
            if old.as_ref().is_some_and(|old| !old.replaceable()) {
                return Err(edited_by_user());
            }
            let (recipe, elements) = compile(recipe, look_given)?;
            let report = report(&elements.iter().collect::<Vec<_>>(), column_mm, image);
            return Ok(Drawn { revision: Revision::Replace { recipe, elements }, place, live, report, done: Revised::default() });
        }
        Task::Add { recipe, look_given } => {
            let (recipe, elements) = compile(recipe, look_given)?;
            Revision::Add { recipe, elements }
        }
        Task::Edit(edit) => Revision::Edit(edit),
    };
    let old = old.ok_or_else(|| ToolError::invalid("`ref` is required"))?;
    let (board, done) = old.revise(&revision).map_err(not_changed)?;
    let report = report(&board.drawn(), column_mm, image);
    Ok(Drawn { revision, place, live, report, done })
}

pub(crate) fn not_changed(err: String) -> ToolError {
    ToolError::invalid(format!("Nothing was changed. {err}"))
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
        let fresh = || match &self.revision {
            Revision::Replace { recipe, elements } | Revision::Add { recipe, elements } => Ok(fence(&figure::scene(recipe, elements))),
            Revision::Edit(_) => Err(ToolError::invalid("`ref` is required")),
        };
        let edit = match &self.place {
            Place::End(heading) => return Ok(vec![doc_ops::append_splice(layout, norm, &fresh()?, heading.as_deref())?]),
            Place::Before(r) => BlockEdit::InsertBefore { r: r.clone(), markdown: fresh()? },
            Place::After(r) => BlockEdit::InsertAfter { r: r.clone(), markdown: fresh()? },
            Place::Onto(r) => {
                let Found::One { content, .. } = find(layout, norm, Some(r))? else {
                    return Err(ToolError::invalid("`ref` is required"));
                };
                let old = content.board()?;
                if self.replaces() && !old.replaceable() {
                    return Err(edited_by_user());
                }
                let (board, _) = old.revise(&self.revision).map_err(not_changed)?;
                BlockEdit::Replace { r: r.clone(), markdown: fence(&board.to_json()) }
            }
        };
        doc_ops::block_edits_to_splices(layout, norm, &[edit])
    }

    /// 要写到正打开着的画布上
    pub(crate) fn live(&self) -> bool {
        self.live
    }

    /// 整张换掉原来的图
    pub(crate) fn replaces(&self) -> bool {
        matches!(self.revision, Revision::Replace { .. })
    }

    pub(crate) fn revision(&self) -> &Revision {
        &self.revision
    }

    /// 写到画布上之后的工具结果。`done` 是画布上实际的改动
    pub(crate) fn finish_live(mut self, done: Revised, meta: Value) -> Value {
        self.done = done;
        let mut out = meta;
        self.finish(&mut out);
        out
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
            Place::Onto(r) => Some(json!(r)),
            _ => None,
        };
        if let Some(r) = written.or_else(kept) {
            out.insert("ref".into(), r);
        }
        let Revised { edited, renamed } = self.done;
        for (key, ids) in [("added", edited.added), ("removed", edited.removed)] {
            if !ids.is_empty() {
                out.insert(key.into(), json!(ids));
            }
        }
        if !renamed.is_empty() {
            // 写的 id 画布上已经有了，换成了新的
            out.insert("renamed".into(), Value::Object(renamed.into_iter().map(|(old, new)| (old, json!(new))).collect()));
        }
        out.extend(self.report);
    }
}

/// `read_board` 找到的东西
pub(crate) enum Found {
    One { r: String, content: Content },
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
    let one = |index: usize, code: &str| Found::One { r: block_ref(index, &blocks[index]), content: Content::Code(code.to_string()) };
    if let Some(r) = r {
        let index = layout.resolve_ref(norm, r)?;
        let code = whiteboard_code(&blocks[index])
            .ok_or_else(|| ToolError::invalid(format!("Block `{r}` is not a whiteboard; call read_board without `ref` to list them, or use `position: \"after\"` to draw next to it")))?;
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
        Found::One { r, content } => {
            let board = content.board()?;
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
                if board.adjusted && !board.edited {
                    out.insert("edited_since_drawn".into(), json!("with edit_board; redrawing from the source would drop those changes"));
                }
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
    Write(WriteArgs),
    Read { found: Found, args: ReadBoardArgs, meta: Value },
}

pub(crate) enum BoardDone {
    Drawn(Box<Drawn>),
    Read(Value),
}

impl BoardJob {
    pub(crate) fn execute(self) -> Result<BoardDone, ToolError> {
        match self {
            Self::Write(args) => draw(args).map(|drawn| BoardDone::Drawn(Box::new(drawn))),
            Self::Read { found, args, meta } => read(found, &args, &meta).map(BoardDone::Read),
        }
    }
}

#[cfg(test)]
mod tests;
