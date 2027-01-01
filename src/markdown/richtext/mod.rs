//! 真正的所见即所得（WYSIWYG）富文本文档模型：
//! - 每个文本块与表格单元格以 `RichText`（带样式片段 + 图片原子）存储，点击编辑时永不跳出原始 Markdown 语法
//! - 同时解析 Markdown 图片 `![alt](url)` 与 HTML `<img src="..." alt="..." width="..." />` 标签
//! - 直接映射到 `gpui_kit::base::text::editor_host::BlockNode`（带稳定 `leaf_key`）用于统一渲染、命中测试与光标定位
//! - 支持实时块级与行内快捷触发、UTF-16 偏移换算（Windows 中文输入法 IME）与 100 步撤销重做

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_BLOCK_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_global_block_id() -> u64 {
    NEXT_BLOCK_ID.fetch_add(1, Ordering::Relaxed)
}

use std::sync::Arc;

use crate::markdown::blocks::Ctn;
use crate::markdown::inline::{Kind, Style};
use crate::storage::fileio::FileFormat;

const MAX_UNDO_STEPS: usize = 200;
/// 连续输入停顿超过这么久，下一段输入单独算一步撤销
const TYPING_GROUP_PAUSE: std::time::Duration = std::time::Duration::from_millis(1500);
/// `editor_host` 中每个内联图片原子占用的占位符（U+FFFC，3 字节 UTF-8）。
pub const IMAGE_ATOM_CHAR: char = '\u{FFFC}';
pub const IMAGE_ATOM_LEN: usize = 3;
/// 硬换行在模型里的字符。和软换行 `\n` 一样占 1 个字节、显示也一样，光标几何按字节对齐不受影响；
/// 保存时写成反斜杠换行，在标题和表格里写成 `<br>`。
pub const HARD_BREAK: char = '\r';

/// 行内内容所在的位置，决定换行和 `|` 怎么写。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineContext {
    /// 段落、引用、列表项：可以换行
    Block,
    /// 标题：只能一行
    SingleLine,
    /// 表格单元格：只能一行，`|` 要转义
    TableCell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InlineFormat {
    Bold,
    Italic,
    Strikethrough,
    Code,
}

impl InlineFormat {
    fn kind(self) -> Kind {
        match self {
            Self::Bold => Kind::Strong,
            Self::Italic => Kind::Emphasis,
            Self::Strikethrough => Kind::Delete,
            Self::Code => Kind::Code,
        }
    }

    fn test(self, s: &Style) -> bool {
        match self {
            Self::Bold => s.bold,
            Self::Italic => s.italic,
            Self::Strikethrough => s.strike,
            Self::Code => s.code,
        }
    }

    fn markers(self, content: &str) -> (String, String) {
        match self {
            Self::Bold => ("**".into(), "**".into()),
            Self::Italic => ("*".into(), "*".into()),
            Self::Strikethrough => ("~~".into(), "~~".into()),
            Self::Code => {
                let mut longest = 0;
                let mut run = 0;
                for c in content.chars() {
                    if c == '`' {
                        run += 1;
                        longest = longest.max(run);
                    } else {
                        run = 0;
                    }
                }
                let ticks = "`".repeat(longest + 1);
                if longest > 0 {
                    (format!("{ticks} "), format!(" {ticks}"))
                } else {
                    (ticks.clone(), ticks)
                }
            }
        }
    }
}


mod block;
mod block_ops;
mod codec;
mod find_replace;
mod footnote_ops;
mod history;
mod leaf_edit;
mod link_edit;
#[cfg(test)]
mod link_edit_tests;
mod list_ops;
mod reveal;
mod rich_text;
mod source_sync;
mod stray_breaks;
mod table_and_query;
mod table_data;
mod text_util;
#[cfg(test)]
mod tests;

pub use block::{LeafAddr, RichBlock, encode_block_leaf_key, encode_table_cell_key};
pub use block_ops::WhiteboardUploadFinish;
pub use link_edit::{LinkChange, LinkDraft};
pub use rich_text::{RichText, shift_offset};
pub use source_sync::SourceSyncTarget;
pub use table_data::{grid_from_markdown, grid_from_sheet_text, grid_from_tsv, single_cell_text};
pub use text_util::{
    audio_html, clamp_str_boundary, code_lang, extract_video_src, is_image_extension,
    is_video_extension, next_word_in_str, ordered_marker, prev_word_in_str, utf16_to_utf8_in,
    utf8_to_utf16_in, video_html, word_range_in,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub block_index: usize,
    pub leaf_key: u64,
    pub addr: LeafAddr,
    pub byte_range: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorSnapshot {
    pub leaf: Option<LeafAddr>,
    pub anchor: usize,
    pub head: usize,
}

impl Default for CursorSnapshot {
    fn default() -> Self {
        Self {
            leaf: Some(LeafAddr::Block(0)),
            anchor: 0,
            head: 0,
        }
    }
}

/// 文档里的一个位置：某个叶子（块或表格单元格）里的字节偏移。跨块选区的两端用它表示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocPos {
    pub leaf: LeafAddr,
    pub offset: usize,
}

/// 连续输入合并成一步撤销时，记下上一次输入在哪、是输入还是删除、什么时候。
#[derive(Clone, Copy, Debug)]
struct TypingGroup {
    leaf: LeafAddr,
    deleting: bool,
    caret: usize,
    last_char: Option<char>,
    at: std::time::Instant,
}

/// 结构共享撤销快照：相邻快照之间未改动的 `RichBlock` 与 `nest` 通过 `Arc::clone` 零拷贝复用，
/// 避免 120 步撤销栈在千块文档上整文档深拷贝导致数十 MB 内存膨胀。
#[derive(Clone, Debug)]
struct UndoSnapshot {
    blocks: Vec<Arc<RichBlock>>,
    nest: Arc<HashMap<u64, Vec<Ctn>>>,
    /// 这些块对应的原文：全局替换、源码模式、AI 编辑会整份换掉它，撤销时要一起换回来，
    /// 否则没改过的块找不到原文，保存会重排整篇格式
    source: Arc<SourceMap>,
    cursor: CursorSnapshot,
}

/// 打开时某一块的原文。块没被改过就原样写回，保存不会动用户没碰过的内容。
#[derive(Clone, Debug, PartialEq)]
struct BlockOrigin {
    /// 对应的块 ID：块被拆分、移动、删除后照样能找到
    id: u64,
    /// 刚解析出来时的 128 位内容指纹，和当前块指纹及容器路径都相等就说明没改过（撤销回原样也算）
    parsed_fp: u128,
    parsed_kind: std::mem::Discriminant<RichBlock>,
    parsed_is_list_item: bool,
    nest: Vec<Ctn>,
    text: String,
    /// 原文中上一块结尾到这一块开头之间的内容（空行）
    gap_before: String,
}

/// 原文的块划分。
#[derive(Clone, Debug, Default)]
struct SourceMap {
    /// 按原文次序排，下标就是第几块，用来判断两块原来是否相邻。
    /// AI 每次修改都换一份新的，每步撤销各留一份：没变的块共用同一条，大文档改几百次也不会各存一份全文
    origins: Vec<Arc<BlockOrigin>>,
    /// 最后一块之后的内容，通常是结尾的换行
    trailing: String,
}

/// `RichDoc::adopt_content` 换下来的旧内容，只用来挪到别处释放。
pub struct ReplacedContent {
    _blocks: Vec<RichBlock>,
    _nest: HashMap<u64, Vec<Ctn>>,
    _source: Arc<SourceMap>,
}

#[derive(Clone, Debug)]
pub struct RichDoc {
    pub blocks: Vec<RichBlock>,
    pub file_path: Option<PathBuf>,
    pub dirty: bool,
    /// 内容单调递增版本号（用于大纲/有序编号/自动恢复/TOC 高度缓存 O(1) 命中校验）
    pub revision: u64,
    /// 链接/脚注定义集合单调递增版本号（定义增删改重排时递增，确保引用块的布局缓存及时失效）
    pub defs_revision: u64,
    /// 文件的 BOM 和换行符，保存时还原；内存里一律是 LF、不带 BOM
    pub file_format: FileFormat,
    source: Arc<SourceMap>,
    cursor_snapshot: CursorSnapshot,
    undo_stack: Vec<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    /// 正在合并的连续输入；任何别的修改（push_undo）都会结束它
    typing: Option<TypingGroup>,
    /// 记过几次撤销（只增不减），用来判断某次操作里有没有另记撤销
    undo_pushes: u64,
    /// 链接定义、脚注定义原文
    defs: Arc<str>,
    /// 当前露出符号的叶子
    revealed: Option<LeafAddr>,
    /// 块外面的容器（引用、列表项内容区），按块 id 记；没有记录的块不在容器里
    pub nest: HashMap<u64, Vec<Ctn>>,
    /// 新写出或缩进变更的列表每层空格数（默认 4，可在编辑器设置切换为 2 / 4）
    indent_width: usize,
    /// 对齐缩进：子列表项与上级列表项正文列对齐
    align_indent: bool,
}

