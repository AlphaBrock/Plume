//! 对 AI 公开的工具：名称、说明、参数 JSON Schema 与参数读取。无界面模式下的实现在 [`super::headless`]。
//!
//! 块引用格式为 `b<序号>~<指纹>`：序号是块在文档里的位置，指纹是不含块 ID 的内容指纹的低 32 位。
//! 写入工具按它定位块：序号对不上时按指纹在全文里找，找不到或不唯一就报 `stale_ref`（见 [`super::doc_ops`]）。

use serde_json::{Map, Value, json};

use crate::markdown::richtext::RichBlock;

pub(crate) const MAX_BLOCKS: usize = 1000;
pub(crate) const MAX_LIST_FILES: usize = 2000;
pub(crate) const MAX_SEARCH_LINES: usize = 500;

/// 工具执行失败：`code` 给程序判断，`message` 告诉模型怎么改
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl ToolError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_arguments", message)
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({ "code": self.code, "message": self.message })
    }
}

/// 工具参数（`arguments` 对象）的读取与校验
pub(crate) struct Args<'a>(pub(crate) &'a Map<String, Value>);

impl<'a> Args<'a> {
    pub(crate) fn str(&self, key: &str) -> Result<&'a str, ToolError> {
        self.opt_str(key)?
            .ok_or_else(|| ToolError::invalid(format!("`{key}` (string) is required")))
    }

    pub(crate) fn opt_str(&self, key: &str) -> Result<Option<&'a str>, ToolError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(ToolError::invalid(format!("`{key}` must be a string"))),
        }
    }

    pub(crate) fn opt_bool(&self, key: &str) -> Result<Option<bool>, ToolError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(ToolError::invalid(format!("`{key}` must be true or false"))),
        }
    }

    pub(crate) fn opt_usize(&self, key: &str) -> Result<Option<usize>, ToolError> {
        match self.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .map(|n| Some(usize::try_from(n).unwrap_or(usize::MAX)))
                .ok_or_else(|| ToolError::invalid(format!("`{key}` must be a non-negative integer"))),
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&'a Value> {
        self.0.get(key).filter(|v| !v.is_null())
    }
}

/// 块引用：`b<序号>~<指纹低 32 位>`
pub(crate) fn block_ref(index: usize, block: &RichBlock) -> String {
    format!("b{index}~{:08x}", block.content_fingerprint_ignoring_id() as u32)
}

pub(crate) fn block_kind(block: &RichBlock) -> &'static str {
    match block {
        RichBlock::Frontmatter { .. } => "frontmatter",
        RichBlock::Heading { .. } => "heading",
        RichBlock::Paragraph { .. } => "paragraph",
        RichBlock::Blockquote { .. } => "blockquote",
        RichBlock::Alert { .. } => "alert",
        RichBlock::BulletListItem { .. } => "bullet_item",
        RichBlock::OrderedListItem { .. } => "ordered_item",
        RichBlock::TaskListItem { .. } => "task_item",
        RichBlock::CodeBlock { .. } => "code",
        RichBlock::Table { .. } => "table",
        RichBlock::ThematicBreak { .. } => "thematic_break",
        RichBlock::MathBlock { .. } => "math",
        RichBlock::HtmlBlock { .. } => "html",
        RichBlock::Definition { .. } => "definition",
        RichBlock::FootnoteDef { .. } => "footnote",
        RichBlock::Toc { .. } => "toc",
    }
}

const COLUMN_DESC: &str = "Column width in mm the figure will be printed at, to check text size (default 89, single column; 183 is double)";
/// `draw_board` 里科研图描述的写法（见 `whiteboard/figure/spec.rs`）
const FIGURE_DESC: &str = "Instead of `mermaid`: a figure with panels, regions and nodes placed on a grid of [column, row] \
(0-based, fractions allowed). Fields: `title`, `width_mm` (adds a frame that prints exactly this wide, e.g. 89 or 183), \
`regions`, `nodes`, `edges`; or `panels`: a list of {id, title, regions, nodes, edges}, with optional `panel_columns`. \
Node: {id, label or tex, at: [column, row], shape: box|round|ellipse|circle|diamond|cylinder|hexagon|slanted|double|text|formula, \
role: input|process|emphasis|output, fill, stroke}. \
Region (drawn behind nodes): {id, label, kind: area|cell|nucleus|organelle|membrane, from: [column, row], to: [column, row], \
role, fill, stroke, dashed}; it covers the cells from `from` up to but not including `to`, so a membrane can be \
{from: [0, 0.9], to: [4, 1.1]} with a receptor at [1, 0.5]. \
Edge: {from, to, kind: activate|inhibit|line|both, label, dashed, route: elbow|straight|curve, from_side, to_side: top|right|bottom|left}; \
`inhibit` ends in ⊣. Example: {\"width_mm\": 89, \"regions\": [{\"id\": \"cell\", \"label\": \"Cytoplasm\", \"kind\": \"cell\", \
\"from\": [0, 0], \"to\": [2, 1]}], \"nodes\": [{\"id\": \"RAF\", \"label\": \"RAF\", \"at\": [0, 0]}, {\"id\": \"MEK\", \"label\": \"MEK\", \
\"at\": [1, 0], \"role\": \"emphasis\"}, {\"id\": \"drug\", \"label\": \"Trametinib\", \"at\": [2, 0], \"shape\": \"hexagon\"}], \
\"edges\": [{\"from\": \"RAF\", \"to\": \"MEK\"}, {\"from\": \"drug\", \"to\": \"MEK\", \"kind\": \"inhibit\"}]}";
const PATH_DESC: &str = "Absolute path, or a path relative to a workspace folder";

/// `edit_board` 里每条修改的写法（见 `whiteboard/figure/edit.rs`）
const CHANGES_DESC: &str = "List of changes, applied in order; if one fails, nothing is changed. Ids come from `read_board`. \
{op: \"set\", id, label or tex, role, fill (a color or \"none\"), stroke, dashed, shape, size: [width, height]} changes a shape or text; \
{op: \"set\", id, label, kind: activate|inhibit|line|both, route: elbow|straight|curve, from, to, dashed, stroke} changes a connection; \
{op: \"add\", id, label or tex, shape, role, next_to: id, side: right|left|top|bottom} adds a node in the free space on that side; \
{op: \"connect\", from, to, kind, label, dashed, route} adds a connection; \
{op: \"move\", id, next_to, side} or {op: \"move\", id, by: [dx, dy]} moves an element, its connections follow; \
{op: \"delete\", id} deletes an element and its connections. \
Shapes and roles are the same as in `draw_board`.";

/// 工具名是否存在
pub(crate) fn is_known(name: &str) -> bool {
    definitions()
        .as_array()
        .is_some_and(|tools| tools.iter().any(|t| t["name"] == name))
}

/// 写入类工具（会记入活动日志）
pub(crate) fn is_write(name: &str) -> bool {
    matches!(
        name,
        "create_doc" | "edit_doc" | "replace_text" | "append_doc" | "rename_doc" | "delete_doc" | "draw_board" | "edit_board"
    )
}

/// 只读的工具：不改文档，用户还在考虑要不要允许别的操作时也可以先执行。
/// 桥接进程每次调用前先问一遍窗口状态，这一问被挡住的话，后面的只读调用也发不出来
pub(crate) fn is_read_only(name: &str) -> bool {
    matches!(name, super::pipe::STATUS_TOOL | "get_context" | "list_files" | "search" | "read_doc" | "read_board")
}

fn tool(name: &str, title: &str, description: &str, input: Value, read_only: bool, destructive: bool) -> Value {
    let mut annotations = json!({ "title": title, "readOnlyHint": read_only, "openWorldHint": false });
    if !read_only {
        annotations["destructiveHint"] = json!(destructive);
        annotations["idempotentHint"] = json!(false);
    }
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": input,
        "annotations": annotations,
    })
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// `tools/list` 返回的工具清单
pub(crate) fn definitions() -> Value {
    json!([
        tool(
            "get_context",
            "Get Plume context",
            "Get Plume's version, whether the Plume window is connected (`live`) or files are accessed \
             directly on disk (`headless`), the workspace folders you may access, and the open tabs.",
            object(json!({}), &[]),
            true,
            false,
        ),
        tool(
            "list_files",
            "List Markdown files",
            "List the Markdown files in the user's Plume workspaces (hidden folders, `node_modules` and \
             `target` are skipped). `glob` filters by path relative to the workspace, e.g. `notes/**/*.md`; \
             a pattern without `/` matches file names.",
            object(
                json!({
                    "glob": { "type": "string", "description": "Optional glob filter (`*`, `**`, `?`, `{a,b}`)" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_LIST_FILES, "description": "Most files to return (default 200)" }
                }),
                &[],
            ),
            true,
            false,
        ),
        tool(
            "search",
            "Search Markdown files",
            "Search the Markdown files in the user's Plume workspaces. Returns matching lines grouped by \
             file, each with its 1-based line number and the `ref` of the block that contains it.",
            object(
                json!({
                    "query": { "type": "string", "description": "Text to find, or a regular expression when `regex` is true" },
                    "regex": { "type": "boolean", "description": "Treat `query` as a regular expression (default false)" },
                    "case_sensitive": { "type": "boolean", "description": "Default false" },
                    "whole_word": { "type": "boolean", "description": "Default false" },
                    "glob": { "type": "string", "description": "Optional glob filter on the relative path" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_SEARCH_LINES, "description": "Most matching lines to return (default 100)" }
                }),
                &["query"],
            ),
            true,
            false,
        ),
        tool(
            "read_doc",
            "Read a Markdown document",
            "Read a Markdown document from the user's Plume workspaces. `view: \"markdown\"` returns the \
             full text; `\"blocks\"` returns the document split into blocks, each with a stable `ref` \
             (e.g. `b3~1f2e3d4c`) to use with `edit_doc`; `\"outline\"` returns only the headings with \
             their refs. Without `view`, small documents come back as markdown and large ones as an outline.",
            object(
                json!({
                    "path": { "type": "string", "description": PATH_DESC },
                    "view": {
                        "type": "string",
                        "enum": ["markdown", "blocks", "outline"],
                        "description": "What to return (default: markdown, or outline for large documents)"
                    },
                    "start_block": { "type": "integer", "minimum": 0, "description": "blocks view: index of the first block to return (default 0)" },
                    "max_blocks": { "type": "integer", "minimum": 1, "maximum": MAX_BLOCKS, "description": "blocks view: how many blocks to return (default 200)" }
                }),
                &["path"],
            ),
            true,
            false,
        ),
        tool(
            "create_doc",
            "Create a Markdown document",
            "Create a new Markdown file (.md or .markdown) inside a workspace folder. Fails if the file \
             already exists; missing parent folders are created.",
            object(
                json!({
                    "path": { "type": "string", "description": PATH_DESC },
                    "markdown": { "type": "string", "description": "The document content" },
                    "open": { "type": "boolean", "description": "Open it in a background tab when the Plume window is connected (default true)" }
                }),
                &["path", "markdown"],
            ),
            false,
            false,
        ),
        tool(
            "edit_doc",
            "Edit blocks of a document",
            "Change a document block by block, using refs from `read_doc` (blocks or outline view). Each \
             edit is `{op, ref, markdown}` with `op` one of `replace`, `insert_before`, `insert_after`, \
             `delete` (no `markdown`). `markdown` may contain several blocks. All edits apply together or \
             none do: if any ref is stale, nothing changes and the error shows the block's current content. \
             Blocks you do not touch keep their exact bytes.",
            object(
                json!({
                    "path": { "type": "string", "description": PATH_DESC },
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": {
                                "op": { "type": "string", "enum": ["replace", "insert_before", "insert_after", "delete"] },
                                "ref": { "type": "string", "description": "Block ref such as `b3~1f2e3d4c`" },
                                "markdown": { "type": "string", "description": "New Markdown (not used by delete)" }
                            },
                            "required": ["op", "ref"],
                            "additionalProperties": false
                        }
                    }
                }),
                &["path", "edits"],
            ),
            false,
            true,
        ),
        tool(
            "replace_text",
            "Replace exact text",
            "Replace an exact piece of a document's Markdown text. `old_text` must occur exactly \
             `expected_count` times (default 1), matching whitespace and Markdown syntax; include enough \
             surrounding text to make it unique. Best for small changes.",
            object(
                json!({
                    "path": { "type": "string", "description": PATH_DESC },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "expected_count": { "type": "integer", "minimum": 1, "description": "How many times `old_text` occurs; all of them are replaced (default 1)" }
                }),
                &["path", "old_text", "new_text"],
            ),
            false,
            true,
        ),
        tool(
            "append_doc",
            "Append to a document",
            "Append Markdown to the end of a document, or to the end of the section under a heading \
             (before the next heading of the same or a higher level).",
            object(
                json!({
                    "path": { "type": "string", "description": PATH_DESC },
                    "markdown": { "type": "string" },
                    "after_heading": { "type": "string", "description": "Heading text (without `#`) whose section to append to" }
                }),
                &["path", "markdown"],
            ),
            false,
            false,
        ),
        tool(
            "read_board",
            "Read a whiteboard",
            "Read a whiteboard (an ```excalidraw block) in a Markdown document: an image of it, its shapes \
             and texts, what each line connects, the user's comments, and `checks` (overlaps, text that does \
             not fit, lines through shapes, text too small in print). Figures made with `draw_board` also \
             return their `mermaid` or `figure` source to change and redraw. Without `ref`, reads the only whiteboard \
             or lists them all.",
            object(
                json!({
                    "path": { "type": "string", "description": PATH_DESC },
                    "ref": { "type": "string", "description": "Block ref of the whiteboard, or \"open\" for the one open in Plume, with changes not saved yet" },
                    "column_mm": { "type": "integer", "minimum": 30, "maximum": 1000, "description": COLUMN_DESC },
                    "image": { "type": "boolean", "description": "Include a PNG of the whiteboard (default true)" }
                }),
                &["path"],
            ),
            true,
            false,
        ),
        tool(
            "draw_board",
            "Draw a figure on a whiteboard",
            "Draw a scientific figure as an editable whiteboard in a Markdown document; Plume does the layout. \
             For model architectures, workflows and pipelines write `mermaid`: flowchart (with subgraph for \
             modules), stateDiagram-v2, classDiagram, sequenceDiagram or timeline. Color nodes by role with \
             `:::input`, `:::process`, `:::emphasis`, `:::output`, e.g. `A[Image]:::input --> B[Encoder]:::emphasis`; \
             use `-.->` for skip or optional links. For pathways, mechanisms \
             and multi-panel figures, where position carries meaning (inside the nucleus, on the membrane), \
             write `figure`. A node label that is only `$…$` is typeset as a LaTeX formula; in other text use \
             Unicode (λ‖x‖²). `<br/>` breaks a line. Do not draw \
             data plots or make up numbers, and tell the user which relations you were unsure about. Returns \
             an image, `checks` to fix, and the block's `ref`: to improve the figure, call again with that \
             `ref` and `position: \"replace\"`. A whiteboard the user has edited by hand is never replaced \
             (`edited_by_user`): change it with `edit_board`.",
            object(
                json!({
                    "path": { "type": "string", "description": PATH_DESC },
                    "mermaid": { "type": "string", "description": "Mermaid source, without the code fence" },
                    "figure": { "type": "object", "description": FIGURE_DESC },
                    "ref": { "type": "string", "description": "Block ref to place the figure at (default: end of the document)" },
                    "position": {
                        "type": "string",
                        "enum": ["after", "before", "replace", "add"],
                        "description": "Where to put it relative to `ref` (default after); `replace` redraws a whiteboard, `add` draws in the free space of that whiteboard"
                    },
                    "after_heading": { "type": "string", "description": "Instead of `ref`: heading text (without `#`) whose section to append to" },
                    "palette": { "type": "string", "enum": ["soft", "colorblind", "gray"], "description": "Role colors (default soft)" },
                    "look": { "type": "string", "enum": ["paper", "hand"], "description": "Clean lines for papers, or hand-drawn (default paper). With `replace`, omit it to keep the look the user chose" },
                    "column_mm": { "type": "integer", "minimum": 30, "maximum": 1000, "description": COLUMN_DESC },
                    "image": { "type": "boolean", "description": "Include a PNG of the figure (default true)" }
                }),
                &["path"],
            ),
            false,
            true,
        ),
        tool(
            "edit_board",
            "Edit a whiteboard",
            "Change parts of a whiteboard and leave the rest as it is, including whiteboards and elements the user \
             drew by hand: texts, colors, connections, positions, new nodes. Call `read_board` first for the element ids. \
             Use it for small changes and for whiteboards the user has edited; to restructure a figure you drew, \
             redraw it with `draw_board`. Change only what the user asked for. If the user has the whiteboard open, \
             the change appears there as one undo step (`busy` means they are drawing: retry). Returns an image, \
             `checks`, the new `ref`, and the ids that were added or removed.",
            object(
                json!({
                    "path": { "type": "string", "description": PATH_DESC },
                    "ref": { "type": "string", "description": "Block ref of the whiteboard, or \"open\" for the one open in Plume (default: the open one, or the only one)" },
                    "changes": { "type": "array", "items": { "type": "object" }, "description": CHANGES_DESC },
                    "palette": { "type": "string", "enum": ["soft", "colorblind", "gray"], "description": "Recolor everything that uses role colors" },
                    "look": { "type": "string", "enum": ["paper", "hand"], "description": "Restyle the whole whiteboard" },
                    "column_mm": { "type": "integer", "minimum": 30, "maximum": 1000, "description": COLUMN_DESC },
                    "image": { "type": "boolean", "description": "Include a PNG of the whiteboard (default true)" }
                }),
                &["path"],
            ),
            false,
            true,
        ),
        tool(
            "rename_doc",
            "Rename or move a document",
            "Rename or move a Markdown file within the workspaces. Links to it from other documents are \
             not updated.",
            object(
                json!({
                    "path": { "type": "string", "description": PATH_DESC },
                    "new_path": { "type": "string", "description": "New absolute path, or a path relative to a workspace folder" }
                }),
                &["path", "new_path"],
            ),
            false,
            true,
        ),
        tool(
            "delete_doc",
            "Delete a document",
            "Move a Markdown file to the Recycle Bin. The user can restore it from there.",
            object(json!({ "path": { "type": "string", "description": PATH_DESC } }), &["path"]),
            false,
            true,
        ),
        tool(
            "report_progress",
            "Report progress",
            "Tell the user what you are doing: show a short status in Plume's title bar and AI activity \
             panel. Call it with your plan before work spanning several files or steps, then after each \
             step. It does not change any document.",
            object(
                json!({
                    "message": { "type": "string", "description": "What you are doing now, in one short sentence" },
                    "step": { "type": "integer", "minimum": 1, "description": "Current step number, if the work has steps" },
                    "total": { "type": "integer", "minimum": 1, "description": "Total number of steps" },
                    "done": { "type": "boolean", "description": "true when the whole task is finished" }
                }),
                &["message"],
            ),
            true,
            false,
        ),
        tool(
            "open_doc",
            "Open a document in Plume",
            "Show a document to the user in Plume, optionally scrolled to a block. Starts Plume if it is \
             not running.",
            object(
                json!({
                    "path": { "type": "string", "description": PATH_DESC },
                    "ref": { "type": "string", "description": "Optional block ref to scroll to" }
                }),
                &["path"],
            ),
            false,
            false,
        ),
    ])
}
