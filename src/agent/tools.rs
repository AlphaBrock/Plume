//! 对 AI 公开的工具：名称、说明、参数 JSON Schema，以及无界面模式下的实现。
//!
//! 块引用格式为 `b<序号>~<指纹>`：序号是块在文档里的位置，指纹是不含块 ID 的内容指纹的低 32 位。
//! 写入工具（M1）会按它定位块：序号对不上时按指纹在全文里找，找不到或不唯一就报 `stale_ref`。

use std::path::PathBuf;

use serde_json::{Value, json};

use super::paths;
use crate::markdown::richtext::{RichBlock, RichDoc};
use crate::storage::fileio;

/// 默认按 Markdown 全文返回的最大字节数；更大的文档不指定 `view` 时先给大纲
const DEFAULT_MARKDOWN_LIMIT: usize = 256 * 1024;
/// 显式要 Markdown 全文时的上限，超过就要求分页
const MAX_MARKDOWN_BYTES: usize = 1024 * 1024;
/// 读文件的上限（和全局搜索一致）
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_MAX_BLOCKS: usize = 200;
const MAX_BLOCKS: usize = 1000;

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

/// `tools/list` 返回的工具清单
pub(crate) fn definitions() -> Value {
    json!([
        {
            "name": "read_doc",
            "title": "Read a Markdown document",
            "description": "Read a Markdown document from the user's Plume workspaces. \
                `view: \"markdown\"` returns the full text; `\"blocks\"` returns the document split into \
                blocks, each with a stable `ref` (e.g. `b3~1f2e3d4c`) to use with Plume's editing tools; \
                `\"outline\"` returns only the headings with their refs. Without `view`, small documents \
                come back as markdown and large ones as an outline. `path` may be absolute or relative \
                to a workspace folder.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Absolute path, or a path relative to a workspace folder"
                    },
                    "view": {
                        "type": "string",
                        "enum": ["markdown", "blocks", "outline"],
                        "description": "What to return (default: markdown, or outline for large documents)"
                    },
                    "start_block": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "blocks view: index of the first block to return (default 0)"
                    },
                    "max_blocks": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_BLOCKS,
                        "description": "blocks view: how many blocks to return (default 200)"
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            },
            "annotations": {
                "title": "Read document",
                "readOnlyHint": true,
                "openWorldHint": false
            }
        }
    ])
}

/// 工具名是否存在
pub(crate) fn is_known(name: &str) -> bool {
    name == "read_doc"
}

/// 无界面模式下执行工具。`roots` 是允许访问的工作区根目录（已规范化）。
pub(crate) fn call_headless(name: &str, args: &Value, roots: &[PathBuf]) -> Result<Value, ToolError> {
    match name {
        "read_doc" => read_doc(args, roots),
        other => Err(ToolError::new("unknown_tool", format!("unknown tool `{other}`"))),
    }
}

/// 块引用：`b<序号>~<指纹低 32 位>`
pub(crate) fn block_ref(index: usize, block: &RichBlock) -> String {
    format!("b{index}~{:08x}", block.content_fingerprint_ignoring_id() as u32)
}

fn block_kind(block: &RichBlock) -> &'static str {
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

fn opt_usize(args: &Value, key: &str) -> Result<Option<usize>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(|n| Some(n as usize))
            .ok_or_else(|| ToolError::invalid(format!("`{key}` must be a non-negative integer"))),
    }
}

fn read_doc(args: &Value, roots: &[PathBuf]) -> Result<Value, ToolError> {
    let Some(args) = args.as_object() else {
        return Err(ToolError::invalid("arguments must be an object"));
    };
    let path_arg = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::invalid("`path` (string) is required"))?;
    let view = match args.get("view") {
        None | Some(Value::Null) => None,
        Some(Value::String(v)) if matches!(v.as_str(), "markdown" | "blocks" | "outline") => {
            Some(v.as_str())
        }
        Some(_) => {
            return Err(ToolError::invalid("`view` must be \"markdown\", \"blocks\" or \"outline\""));
        }
    };
    let args_value = Value::Object(args.clone());
    let start_block = opt_usize(&args_value, "start_block")?.unwrap_or(0);
    let max_blocks = opt_usize(&args_value, "max_blocks")?
        .unwrap_or(DEFAULT_MAX_BLOCKS)
        .clamp(1, MAX_BLOCKS);

    let path = paths::resolve_existing_markdown(path_arg, roots)?;
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if size > MAX_FILE_BYTES {
        return Err(ToolError::new("too_large", "The file is larger than 16 MB"));
    }
    let (text, format) = fileio::read(&path).map_err(|err| match err.kind() {
        std::io::ErrorKind::InvalidData => {
            ToolError::new("unsupported_file", "The file is not UTF-8 encoded text")
        }
        _ => ToolError::new("io_error", format!("cannot read the file: {err}")),
    })?;

    let view = view.unwrap_or(if text.len() <= DEFAULT_MARKDOWN_LIMIT { "markdown" } else { "outline" });
    if view == "markdown" && text.len() > MAX_MARKDOWN_BYTES {
        return Err(ToolError::new(
            "too_large",
            "The document is larger than 1 MB; read it with `view: \"outline\"` or page through it with `view: \"blocks\"`",
        ));
    }

    let mut out = json!({
        "path": paths::display(&path),
        "mode": "headless",
        "unsaved": false,
        "view": view,
        "bytes": text.len(),
        "line_ending": if format.crlf { "crlf" } else { "lf" },
        "bom": format.bom,
    });
    if view == "markdown" {
        out["markdown"] = Value::String(text);
        return Ok(out);
    }

    let doc = RichDoc::from_markdown(&text, Some(path.clone()));
    out["block_count"] = json!(doc.blocks.len());
    match view {
        "outline" => {
            let outline: Vec<Value> = doc
                .outline()
                .into_iter()
                .map(|item| {
                    json!({
                        "ref": block_ref(item.block_index, &doc.blocks[item.block_index]),
                        "level": item.level,
                        "title": item.title,
                    })
                })
                .collect();
            out["outline"] = Value::Array(outline);
            if text.len() > DEFAULT_MARKDOWN_LIMIT {
                out["note"] = json!(
                    "Large document: showing the outline. Use `view: \"blocks\"` with `start_block` / `max_blocks` to read parts of it."
                );
            }
        }
        _ => {
            let (emitted, spans) = doc.emit_with_spans();
            let end = start_block.saturating_add(max_blocks).min(doc.blocks.len());
            let blocks: Vec<Value> = (start_block.min(end)..end)
                .map(|i| {
                    let block = &doc.blocks[i];
                    let markdown = spans
                        .get(i)
                        .and_then(|r| emitted.get(r.clone()))
                        .unwrap_or_default()
                        .trim_end_matches('\n');
                    let mut b = json!({
                        "ref": block_ref(i, block),
                        "kind": block_kind(block),
                        "markdown": markdown,
                    });
                    if let RichBlock::Heading { level, .. } = block {
                        b["level"] = json!(level);
                    }
                    b
                })
                .collect();
            out["start_block"] = json!(start_block);
            out["blocks"] = Value::Array(blocks);
            if end < doc.blocks.len() {
                out["next_block"] = json!(end);
            }
        }
    }
    Ok(out)
}
