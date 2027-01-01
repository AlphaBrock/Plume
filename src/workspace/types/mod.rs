//! 工作区内部枚举、浮层状态结构、斜杠菜单目录表与通用度量/格式化辅助函数。

mod layout;
mod slash;

use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::command::CommandItem;
use gpui_kit::component::Icon;
use gpui_kit::{Pixels, Point};

use crate::markdown::richtext::{LeafAddr, utf16_to_utf8_in, utf8_to_utf16_in};
use crate::markdown::style::AlertKind;
pub(super) use crate::ui::theme::action_button;

pub(super) use layout::{
    DetailsSpan, DocBlockIndex, MeasureCache, MeasureKey, Measured, PlanKey, PlanMemo,
    RULE_ROW_HEIGHT, ResizeAnchor, TextKey, ViewportAnchor, block_has_async_content, estimate_block_height,
    flow_margins, quote_edges, virtualization_disabled,
};
pub(super) use slash::{
    SLASH_COMMON_INDICES, SLASH_GRID_COLS, SLASH_GRID_INDICES, SLASH_SPECS, SlashKind,
    SlashMenuState, SlashSub,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarTab {
    Outline,
    Files,
}

impl SidebarTab {
    /// 在侧栏分段控件里从左到右的位置
    pub(super) fn index(self) -> usize {
        match self {
            Self::Outline => 0,
            Self::Files => 1,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EditorViewMode {
    Wysiwyg,
    SourceCode,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HomeTab {
    Recent,
    /// 文件库：按文件夹浏览当前工作区
    AllDocs,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SettingsPage {
    #[default]
    General,
    Editor,
    Image,
    /// AI 工具接入（MCP）
    Agent,
    /// 本地离线语音听写与模型管理
    Voice,
    Shortcuts,
    Storage,
    About,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum PicGoVerifyState {
    #[default]
    Idle,
    Testing,
    Success(String),
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum UpdateCheckState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(crate::platform::updater::ReleaseUpdateInfo),
    Downloading {
        version: String,
        downloaded: u64,
        total: Option<u64>,
    },
    Installing {
        version: String,
    },
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EmojiTarget {
    /// 在正文当前光标处插入表情符号
    Inline(LeafAddr, usize),
    /// 修改指定提示块（Alert）的自定义 Emoji 图标
    AlertBlock(u64),
}

/// 点外部会自动收起的自绘浮层；记下刚收起的是哪个，避免同一次点击落在触发按钮上又把它打开。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OverlayKind {
    Slash,
    Fence,
    Block(u64),
    Emoji(EmojiTarget),
    Find,
    /// 自绘菜单（右键菜单、下拉按钮），带菜单键
    Menu(u64),
}

#[derive(Clone)]
pub(super) struct EmojiPickerState {
    pub(super) target: EmojiTarget,
    /// 0 = 最近，1..=7 对应 `emoji::categories()` 的 7 个分类
    pub(super) category_idx: usize,
    pub(super) anchor: Point<Pixels>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InsertEdge {
    Above,
    Below,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BlockMenuSub {
    Add(InsertEdge),
    AddTable(InsertEdge),
    AddCallout(InsertEdge),
}

impl BlockMenuSub {
    pub(super) fn edge(self) -> InsertEdge {
        match self {
            Self::Add(e) | Self::AddTable(e) | Self::AddCallout(e) => e,
        }
    }
}

#[derive(Clone)]
pub(super) struct BlockMenuState {
    pub(super) block_idx: usize,
    pub(super) block_id: u64,
    pub(super) anchor: Point<Pixels>,
    pub(super) sub: Option<BlockMenuSub>,
    pub(super) table_hover: Option<(usize, usize)>,
}

/// 输入 ```` ``` ```` 后的代码块语言自动补全浮层状态
#[derive(Clone)]
pub(super) struct FenceMenuState {
    pub(super) addr: LeafAddr,
    pub(super) query: String,
    pub(super) selected: usize,
}

/// 输入 `:keyword` 后的 Emoji 自动补全浮层状态
#[derive(Clone)]
pub(super) struct EmojiAutocompleteState {
    pub(super) addr: LeafAddr,
    /// `:` 字符在叶子渲染文本中的字节偏移
    pub(super) trigger_offset: usize,
    pub(super) query: String,
    pub(super) selected: usize,
}

/// 脚注引用悬停/点击固定批注浮层状态
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FootnotePopoverState {
    pub(super) leaf_key: u64,
    pub(super) addr: LeafAddr,
    /// 脚注原子在叶子显示文本中的字节范围
    pub(super) range: Range<usize>,
    pub(super) label: String,
    /// 单击脚注胶囊后固定展示，直到点外部 / Esc / 滚动关闭
    pub(super) pinned: bool,
}

/// 侧边栏顶栏与编辑器文档标签栏的统一高度（紧凑 35px = 34px 内容区 + 1px 底部分隔线，左右齐平）。
pub(super) const PANEL_HEADER_HEIGHT: f32 = 35.0;

/// 侧边栏收起按钮与标签栏列表下拉按钮的统一尺寸。
pub(super) const PANEL_HEADER_BTN_SIZE: f32 = 26.0;

/// 浮动格式工具栏展开总高度（含上下留白与阴影空间）。
pub(super) const FORMAT_BAR_HEIGHT: f32 = 54.0;

/// 命令面板浮层快照（以编辑器区域居中定位，而非全局窗口居中）。
pub(super) struct CommandPaletteOverlay {
    pub(super) group_specs: Rc<Vec<(String, Vec<CommandItem>)>>,
    pub(super) action_matrix: Rc<Vec<Vec<PaletteAction>>>,
}

#[derive(Clone)]
pub(super) enum PaletteAction {
    GoHome,
    OpenSettings,
    JumpHeading(usize),
    OpenFile(PathBuf),
    NewFile,
    OpenDialog,
    Save,
    SaveAs,
    History,
    Sync,
    UploadLocalImages,
    ExportHtml,
    ExportPdf,
    ExportDocx,
    OpenSample,
    ToggleFind,
    SetMode(EditorViewMode),
    ToggleSidebar,
    ToggleShortcuts,
    ToggleAgentPanel,
    ToggleFocus,
    ToggleFocusMode,
    /// 开始放映：`true` 从光标所在页开始
    StartPresentation(bool),
    OpenScratchBoard,
    ToggleVoiceDictation,
    ToggleMeetingMode,
    ToggleTypewriter,
    SetPageWidth(crate::storage::PageWidth),
    InsertCodeBlock,
    InsertMermaid,
    InsertMathBlock,
    InsertTable,
    InsertAlert(AlertKind),
    InsertDivider,
}

/// 硬换行（Shift+Enter）插入的文字。
pub(super) const HARD_BREAK_STR: &str = "\r";

/// 显示文本的 UTF-8 / UTF-16 偏移换算（输入法接口用），不做 Markdown 解析
pub(super) struct TextUnits(String);

impl TextUnits {
    pub(super) fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub(super) fn utf8_to_utf16(&self, byte_offset: usize) -> usize {
        utf8_to_utf16_in(&self.0, byte_offset)
    }

    pub(super) fn utf16_to_utf8(&self, utf16_offset: usize) -> usize {
        utf16_to_utf8_in(&self.0, utf16_offset)
    }
}

pub(super) fn lucide_icon(path: &'static str) -> Icon {
    Icon::default().path(path)
}

/// 另存时补扩展名。`笔记 v1.2` 里的 `.2` 是版本号，不算扩展名。
pub(super) fn ensure_extension(path: PathBuf, ext: &str) -> PathBuf {
    let has_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| !e.is_empty() && !e.starts_with(|c: char| c.is_ascii_digit()) && !e.contains(' '));
    if has_ext { path } else { append_extension(path, ext) }
}

/// 导出的格式是定死的：文件名不以 `.ext` 结尾就补上，不管里面有没有别的点。
pub(super) fn with_export_extension(path: PathBuf, ext: &str) -> PathBuf {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
        path
    } else {
        append_extension(path, ext)
    }
}

/// 接在整个文件名后面；`Path::with_extension` 会把 `v1.2` 变成 `v1.pdf`
fn append_extension(path: PathBuf, ext: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(ext);
    path.with_file_name(name)
}

pub(super) fn mermaid_template_source(kind: &str) -> &'static str {
    match kind {
        "seq" => "sequenceDiagram\n    participant U as User\n    participant S as Server\n    U->>S: Request\n    S-->>U: Response",
        "state" => "stateDiagram-v2\n    [*] --> Draft\n    Draft --> Review\n    Review --> Published\n    Published --> [*]",
        "class" => "classDiagram\n    class Document {\n        +String title\n        +render()\n    }\n    class Block\n    Document --> Block",
        "er" => "erDiagram\n    USER ||--o{ NOTE : writes\n    NOTE ||--|{ TAG : has",
        _ => "flowchart LR\n    A[Start] --> B{Ready?}\n    B -->|Yes| C[Ship]\n    B -->|No| D[Polish]",
    }
}

/// 已上传图床并确认打得开、等待删除的本地临时图片（见 `flush_upload_cleanup`）
pub(super) struct UploadCleanup {
    /// 插入这张图的标签
    pub(super) tab_id: u64,
    pub(super) path: PathBuf,
    /// 文档里占位用的本地路径（还被引用就不删）
    pub(super) url: String,
    /// 那篇文档存到过哪些文件（另存为之后旧文件也算）；没保存过是空的
    pub(super) docs: Vec<PathBuf>,
}

/// 在表格当前行列旁边插入的四个方向。
#[derive(Clone, Copy)]
pub(super) enum TableEdit {
    RowAbove,
    RowBelow,
    ColLeft,
    ColRight,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_names_keep_dots_and_always_get_the_right_extension() {
        let export = |name: &str| with_export_extension(PathBuf::from(name), "pdf");
        assert_eq!(export("plan v1.2"), PathBuf::from("plan v1.2.pdf"));
        assert_eq!(export("v"), PathBuf::from("v.pdf"));
        assert_eq!(export("a.PDF"), PathBuf::from("a.PDF"));
        assert_eq!(export("notes.md"), PathBuf::from("notes.md.pdf"));

        let save = |name: &str| ensure_extension(PathBuf::from(name), "md");
        assert_eq!(save("plan v1.2"), PathBuf::from("plan v1.2.md"));
        assert_eq!(save("notes.txt"), PathBuf::from("notes.txt"));
        assert_eq!(save("notes"), PathBuf::from("notes.md"));
    }
}
