//! 工作区内部枚举、浮层状态结构、斜杠菜单目录表与通用度量/格式化辅助函数。

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::command::CommandItem;
use gpui_kit::component::Icon;
use gpui_kit::{Pixels, Point, Styled, px};

use crate::markdown::blocks::Ctn;
use crate::markdown::richtext::{
    LeafAddr, RichBlock, RichDoc, RichText, utf16_to_utf8_in, utf8_to_utf16_in,
};
use crate::markdown::style::AlertKind;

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
pub(super) enum SlashKind {
    Paragraph,
    Heading(u8),
    Bullet,
    Ordered,
    Task,
    Quote,
    /// 统一「高亮块 >」子菜单入口（包含 NOTE / TIP / IMPORTANT / WARNING / CAUTION 与自定义表情高亮块）
    CalloutMenu,
    Alert(AlertKind),
    AlertEmoji,
    Emoji,
    CodeBlock,
    Mermaid,
    Whiteboard,
    MathBlock,
    InlineMath,
    Table,
    ImageLocal,
    ImageUrl,
    VideoLocal,
    Divider,
    Link,
    Toc,
    Footnote,
    HtmlBlock,
}

pub(super) struct SlashSpec {
    pub(super) kind: SlashKind,
    pub(super) icon: &'static str,
    /// 彩色列表图标颜色
    pub(super) color: u32,
    pub(super) keywords: &'static [&'static str],
}

pub(super) const SLASH_SPECS: &[SlashSpec] = &[
    // 0
    SlashSpec {
        kind: SlashKind::Paragraph,
        icon: "icons/type.svg",
        color: 0x3b82f6,
        keywords: &["text", "paragraph", "p", "zhengwen", "zw", "wenben", "正文", "段落"],
    },
    // 1
    SlashSpec {
        kind: SlashKind::Heading(1),
        icon: "icons/heading-1.svg",
        color: 0x3b82f6,
        keywords: &["h1", "heading1", "title", "biaoti", "yiji", "bt", "一级标题", "大标题"],
    },
    // 2
    SlashSpec {
        kind: SlashKind::Heading(2),
        icon: "icons/heading-2.svg",
        color: 0x3b82f6,
        keywords: &["h2", "heading2", "biaoti", "erji", "二级标题"],
    },
    // 3
    SlashSpec {
        kind: SlashKind::Heading(3),
        icon: "icons/heading-3.svg",
        color: 0x3b82f6,
        keywords: &["h3", "heading3", "biaoti", "sanji", "三级标题"],
    },
    // 4
    SlashSpec {
        kind: SlashKind::Heading(4),
        icon: "icons/heading-4.svg",
        color: 0x3b82f6,
        keywords: &["h4", "heading4", "biaoti", "siji", "四级标题"],
    },
    // 5
    SlashSpec {
        kind: SlashKind::Heading(5),
        icon: "icons/heading-5.svg",
        color: 0x3b82f6,
        keywords: &["h5", "heading5", "biaoti", "wuji", "五级标题"],
    },
    // 6
    SlashSpec {
        kind: SlashKind::Heading(6),
        icon: "icons/heading-6.svg",
        color: 0x3b82f6,
        keywords: &["h6", "heading6", "biaoti", "liuji", "六级标题"],
    },
    // 7
    SlashSpec {
        kind: SlashKind::Ordered,
        icon: "icons/list-ordered.svg",
        color: 0x6366f1,
        keywords: &["ol", "ordered", "number", "youxu", "yx", "有序列表"],
    },
    // 8
    SlashSpec {
        kind: SlashKind::Bullet,
        icon: "icons/list.svg",
        color: 0x6366f1,
        keywords: &["ul", "bullet", "list", "liebiao", "wuxu", "wx", "无序列表", "列表"],
    },
    // 9
    SlashSpec {
        kind: SlashKind::Task,
        icon: "icons/square-check.svg",
        color: 0x6366f1,
        keywords: &["todo", "task", "check", "checkbox", "daiban", "renwu", "rw", "db", "待办", "任务", "勾选"],
    },
    // 10
    SlashSpec {
        kind: SlashKind::CodeBlock,
        icon: "icons/braces.svg",
        color: 0x22c55e,
        keywords: &["code", "fence", "daima", "dmk", "dm", "代码块"],
    },
    // 11
    SlashSpec {
        kind: SlashKind::Quote,
        icon: "icons/quote.svg",
        color: 0x64748b,
        keywords: &["quote", "blockquote", "yinyong", "yy", "引用"],
    },
    // 12
    SlashSpec {
        kind: SlashKind::Table,
        icon: "icons/table.svg",
        color: 0x10b981,
        keywords: &["table", "grid", "biaoge", "bg", "表格"],
    },
    // 13
    SlashSpec {
        kind: SlashKind::CalloutMenu,
        icon: "icons/sparkles.svg",
        color: 0xf97316,
        keywords: &["callout", "alert", "highlight", "gaoliang", "glk", "tishi", "高亮块", "提示块"],
    },
    // 14
    SlashSpec {
        kind: SlashKind::Emoji,
        icon: "icons/face-slightly-smiling-plus.svg",
        color: 0xf59e0b,
        keywords: &["emoji", "smiley", "icon", "biaoqing", "bq", "表情", "表情符号"],
    },
    // 15
    SlashSpec {
        kind: SlashKind::ImageLocal,
        icon: "icons/image.svg",
        color: 0xf59e0b,
        keywords: &["image", "img", "photo", "tupian", "tp", "图片", "本地图片"],
    },
    // 16
    SlashSpec {
        kind: SlashKind::ImageUrl,
        icon: "icons/globe.svg",
        color: 0x0ea5e9,
        keywords: &["url", "web", "image", "wangluo", "wl", "网络图片"],
    },
    // 17
    SlashSpec {
        kind: SlashKind::Mermaid,
        icon: "icons/git-branch.svg",
        color: 0x8b5cf6,
        keywords: &["mermaid", "diagram", "chart", "flow", "liuchengtu", "lct", "图表", "流程图"],
    },
    // 18
    SlashSpec {
        kind: SlashKind::MathBlock,
        icon: "icons/sigma.svg",
        color: 0xec4899,
        keywords: &["math", "latex", "katex", "formula", "gongshi", "gs", "公式", "数学公式"],
    },
    // 19
    SlashSpec {
        kind: SlashKind::InlineMath,
        icon: "icons/square-sigma.svg",
        color: 0xd946ef,
        keywords: &["inline", "math", "tex", "hangnei", "行内公式"],
    },
    // 20
    SlashSpec {
        kind: SlashKind::Link,
        icon: "icons/link.svg",
        color: 0x06b6d4,
        keywords: &["link", "href", "url", "lianjie", "lj", "链接"],
    },
    // 21
    SlashSpec {
        kind: SlashKind::Divider,
        icon: "icons/separator-horizontal.svg",
        color: 0x64748b,
        keywords: &["hr", "divider", "line", "fengexian", "fgx", "分割线", "分隔线"],
    },
    // 22
    SlashSpec {
        kind: SlashKind::Toc,
        icon: "icons/table-of-contents.svg",
        color: 0x0284c7,
        keywords: &["toc", "outline", "contents", "mulu", "ml", "目录"],
    },
    // 23
    SlashSpec {
        kind: SlashKind::Footnote,
        icon: "icons/bookmark-plus.svg",
        color: 0x64748b,
        keywords: &["footnote", "ref", "jiaozhu", "jz", "脚注"],
    },
    // 24
    SlashSpec {
        kind: SlashKind::HtmlBlock,
        icon: "icons/file-code.svg",
        color: 0x64748b,
        keywords: &["html", "raw", "embed", "网页"],
    },
    // 25..30：高亮块子项（空查询折叠在「高亮块 >」子菜单内，输入关键字时可直接搜索命中）
    SlashSpec {
        kind: SlashKind::Alert(AlertKind::Note),
        icon: "icons/info.svg",
        color: 0x2563eb,
        keywords: &["note", "info", "callout", "xinxi", "xx", "信息", "提示"],
    },
    SlashSpec {
        kind: SlashKind::Alert(AlertKind::Tip),
        icon: "icons/lightbulb.svg",
        color: 0x16a34a,
        keywords: &["tip", "callout", "jiqiao", "jq", "技巧", "提示"],
    },
    SlashSpec {
        kind: SlashKind::Alert(AlertKind::Important),
        icon: "icons/message-square-warning.svg",
        color: 0x7c3aed,
        keywords: &["important", "callout", "zhongyao", "zy", "重要"],
    },
    SlashSpec {
        kind: SlashKind::Alert(AlertKind::Warning),
        icon: "icons/triangle-alert.svg",
        color: 0xd97706,
        keywords: &["warning", "warn", "callout", "jinggao", "jg", "警告"],
    },
    SlashSpec {
        kind: SlashKind::Alert(AlertKind::Caution),
        icon: "icons/octagon-alert.svg",
        color: 0xdc2626,
        keywords: &["caution", "danger", "callout", "weixian", "wx", "危险", "警示"],
    },
    SlashSpec {
        kind: SlashKind::AlertEmoji,
        icon: "icons/sparkles.svg",
        color: 0xf97316,
        keywords: &["callout", "emoji", "custom", "gaoliang", "表情高亮块", "自定义高亮块"],
    },
    // 31：本地视频（支持拖拽、粘贴与行内直接播放）
    SlashSpec {
        kind: SlashKind::VideoLocal,
        icon: "icons/video.svg",
        color: 0x0ea5e9,
        keywords: &["video", "movie", "mp4", "webm", "media", "shipin", "sp", "视频", "本地视频"],
    },
    // 32：手绘白板（Excalidraw）
    SlashSpec {
        kind: SlashKind::Whiteboard,
        icon: "icons/shapes.svg",
        color: 0x006cca,
        keywords: &["whiteboard", "excalidraw", "draw", "sketch", "canvas", "baiban", "bb", "huaban", "白板", "画板", "手绘"],
    },
];

/// 空查询时顶部 6 列「基础」图标网格（2 行 × 6 列 = 12 项，整齐紧凑）
pub(super) const SLASH_GRID_INDICES: &[usize] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
pub(super) const SLASH_GRID_COLS: usize = 6;
/// 空查询时下方「常用」彩色列表（表格、高亮块子菜单、表情符号、图片、视频等常用 Markdown 元素）
pub(super) const SLASH_COMMON_INDICES: &[usize] = &[12, 13, 14, 15, 16, 31, 10, 32, 17, 18, 19, 20, 21, 22, 23, 24];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SlashSub {
    TableSize,
    Callout,
}

#[derive(Clone)]
pub(super) struct SlashMenuState {
    pub(super) addr: LeafAddr,
    /// `/` 字符所在字节偏移；若是通过左侧 `+` 手柄打开，则为 `None`（不删除正文字符）。
    pub(super) trigger_offset: Option<usize>,
    pub(super) query: String,
    pub(super) selected: usize,
    pub(super) sub: Option<SlashSub>,
    pub(super) table_hover: Option<(usize, usize)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EmojiTarget {
    /// 在正文当前光标处插入表情符号
    Inline(LeafAddr, usize),
    /// 修改指定高亮块（Alert）的自定义 Emoji 图标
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

/// 标准操作按钮（弹窗保存/确认、主页主要操作按钮共用：34px 高、16px 横向内边距、7px 圆角、14px 字号）。
pub(super) fn action_button(id: impl Into<gpui_kit::ElementId>) -> Button {
    Button::new(id)
        .h(px(34.))
        .px(px(16.))
        .rounded(px(7.))
        .text_size(px(14.))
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

/// 虚拟化的高度缓存：环境（有效排版列宽、字号、宽版、界面缩放）变了递增 `env_gen`，
/// 保留旧实测高度作离屏回退，避免缩放/最大化瞬间把全篇退回粗估高度导致滚动条剧烈跳动。
#[derive(Default)]
pub(super) struct MeasureCache {
    pub(super) env: (u32, u32, u8, u32),
    pub(super) env_gen: u64,
    pub(super) blocks: MeasuredBlocks,
    /// 上一帧的虚拟化规划（各块高度与累计位置），纯滚动帧直接复用，见 `plan_virtual_blocks`
    pub(super) plan: Option<PlanMemo>,
}

/// 块 ID → 实测高度。改动都经过这里，好让虚拟化规划知道哪些块的高度要重算：
/// 单块改动记进 `dirty`（附带块下标），批量或就地修改记成 `all_dirty`，下一帧全量重算。
#[derive(Default)]
pub(super) struct MeasuredBlocks {
    map: HashMap<u64, Measured>,
    dirty: Vec<(u64, usize)>,
    all_dirty: bool,
}

/// 单帧累积的逐块改动超过这么多就干脆全量重算
const MAX_TRACKED_DIRTY: usize = 4096;

impl MeasuredBlocks {
    pub(super) fn get(&self, id: &u64) -> Option<&Measured> {
        self.map.get(id)
    }

    #[cfg(test)]
    pub(super) fn contains_key(&self, id: &u64) -> bool {
        self.map.contains_key(id)
    }

    pub(super) fn len(&self) -> usize {
        self.map.len()
    }

    /// 写入实测结果，返回原来的高度。不知道块下标，下一帧全量重算。
    #[cfg(test)]
    pub(super) fn insert(&mut self, id: u64, m: Measured) -> Option<f32> {
        self.store(id, None, m)
    }

    /// 写入第 `idx` 块的实测结果，返回原来的高度。键没变、高度差不到 0.01px 时保留旧记录不动，
    /// 这样滚动时每帧重量在屏块不会让规划失效（排版坐标带着滚动偏移，相减有末位浮点误差）。
    pub(super) fn insert_at(&mut self, idx: usize, id: u64, m: Measured) -> Option<f32> {
        self.store(id, Some(idx), m)
    }

    fn store(&mut self, id: u64, idx: Option<usize>, m: Measured) -> Option<f32> {
        if let Some(old) = self.map.get(&id)
            && old.env_gen == m.env_gen
            && old.key == m.key
            && (old.height - m.height).abs() <= 0.01
        {
            return Some(old.height);
        }
        let old = self.map.insert(id, m).map(|o| o.height);
        self.mark(id, idx);
        old
    }

    pub(super) fn remove(&mut self, id: &u64) -> Option<Measured> {
        let old = self.map.remove(id);
        if old.is_some() {
            self.mark(*id, None);
        }
        old
    }

    /// 就地改一块的记录（下一帧全量重算）
    pub(super) fn get_mut(&mut self, id: &u64) -> Option<&mut Measured> {
        self.all_dirty = true;
        self.map.get_mut(id)
    }

    /// 就地改全部记录（下一帧全量重算）
    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut Measured> {
        self.all_dirty = true;
        self.map.values_mut()
    }

    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.dirty.clear();
        self.all_dirty = true;
    }

    /// 丢掉已不在文档里的块的记录：它们不影响规划，不算改动
    pub(super) fn prune(&mut self, live: impl Fn(&u64) -> bool) {
        self.map.retain(|id, _| live(id));
    }

    fn mark(&mut self, id: u64, idx: Option<usize>) {
        if self.all_dirty {
            return;
        }
        match idx {
            Some(idx) if self.dirty.len() < MAX_TRACKED_DIRTY => self.dirty.push((id, idx)),
            _ => {
                self.all_dirty = true;
                self.dirty.clear();
            }
        }
    }

    /// 取走自上次以来的改动：`None` 表示要全量重算，否则是改过的 `(块 ID, 块下标)`
    pub(super) fn take_dirty(&mut self) -> Option<Vec<(u64, usize)>> {
        let dirty = std::mem::take(&mut self.dirty);
        if std::mem::take(&mut self.all_dirty) { None } else { Some(dirty) }
    }
}

/// 决定上一帧规划能否复用的输入（实测记录的改动另由 `MeasuredBlocks` 逐块追踪）：
/// 文档（版本号、块数、首尾块 ID）、估算行高、是否虚拟化与 `<details>` 折叠隐藏情况。纯滚动时这些都不变。
#[derive(Clone, Copy, PartialEq)]
pub(super) struct PlanKey {
    pub(super) doc: (u64, u64, usize, u64, u64),
    pub(super) line_height: u32,
    pub(super) virtual_on: bool,
    pub(super) hidden_sig: u64,
}

/// 已上传图床、等待删除的本地临时图片（见 `flush_upload_cleanup`）
pub(super) struct UploadCleanup {
    /// 插入这张图的标签
    pub(super) tab_id: u64,
    pub(super) path: PathBuf,
    /// 文档里占位用的本地路径（还被引用就不删）
    pub(super) url: String,
}

/// 一组跨块 `<details> ... </details>`：开、闭块的下标，开块 ID，默认是否展开，闭块是否只有 `</details>`
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DetailsSpan {
    pub(super) open_idx: usize,
    pub(super) close_idx: usize,
    pub(super) open_id: u64,
    pub(super) default_open: bool,
    pub(super) pure_close: bool,
}

/// 每帧都要用、只由文档内容决定的块索引，按 `(标签页, 文档版本)` 缓存，免得每帧扫全文
#[derive(Default)]
pub(super) struct DocBlockIndex {
    /// 标题块下标（大纲高亮跟随滚动用）
    pub(super) headings: Vec<usize>,
    /// 跨块 `<details>` 分组，按开块下标排序
    pub(super) details_spans: Vec<DetailsSpan>,
}

/// 上一帧的规划结果
pub(super) struct PlanMemo {
    pub(super) key: PlanKey,
    /// 各块本帧采用的高度（被 `<details>` 折叠隐藏的块为 0）
    pub(super) heights: Vec<f32>,
    /// `heights` 的前缀和：第 i 块的顶部，末尾多一项是文档总高
    pub(super) tops: Vec<f32>,
    /// 各块是否还从没测过（需要首测）
    pub(super) first_measure: Vec<bool>,
    /// `first_measure` 为真的块下标
    pub(super) unmeasured: Vec<usize>,
}

pub(super) struct Measured {
    pub(super) key: MeasureKey,
    pub(super) env_gen: u64,
    pub(super) height: f32,
}

/// 窗口缩放、最大化/还原、界面缩放或排版宽度变化前捕获的阅读/编辑位置锚点。
#[derive(Clone, Copy, Debug)]
pub(super) struct ViewportAnchor {
    /// `(view_w, view_h, font_bits, page_width, scale_bits)`
    pub(super) layout_key: (u32, u32, u32, u8, u32),
    pub(super) doc_rev: u64,
    pub(super) block_idx: usize,
    pub(super) leaf_addr: Option<LeafAddr>,
    pub(super) caret_offset: Option<usize>,
    /// 缩放前锚点距离视口顶部的逻辑像素偏移
    pub(super) offset_from_top: f32,
    /// 缩放前锚点在视口中的相对纵向比例（`0.0..=1.0`）
    pub(super) rel_y: f32,
}

/// 窗口尺寸/缩放变更后正在收敛对齐的视口锚点。
#[derive(Clone, Copy, Debug)]
pub(super) struct ResizeAnchor {
    pub(super) anchor: ViewportAnchor,
    pub(super) remaining_frames: u8,
}

/// 块的高度取决于这些：内容指纹、所在容器、交互状态（光标在不在里面、是否在编辑等）、异步内容的出图进度。
#[derive(Clone, PartialEq)]
pub(super) struct MeasureKey {
    pub(super) block_fp: u128,
    pub(super) nest: Vec<Ctn>,
    /// 是不是引用的第一块 / 最后一块（决定进出引用时多留的那段空白）
    pub(super) edges: (bool, bool),
    pub(super) state: [bool; 8],
    /// 是否为可折叠源码块（HTML / 公式块，收起态缓存高度供展开→收起滚动补偿使用）
    pub(super) is_collapsible_raw: bool,
    pub(super) epoch: u64,
    pub(super) defs_rev: u64,
}

/// 设了 PLUME_NO_VIRTUAL 时每块都画（对照截图、排查问题用）。
pub(super) fn virtualization_disabled() -> bool {
    static DISABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DISABLED.get_or_init(|| std::env::var_os("PLUME_NO_VIRTUAL").is_some_and(|v| !v.is_empty()))
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// 块里有没有要异步出图的东西（图片、Mermaid、公式、视频封面、含图片/picture 的 HTML 块）：有的话出图后高度会变。
pub(super) fn block_has_async_content(block: &RichBlock) -> bool {
    if block.video_src().is_some() {
        return true;
    }
    let text_async = |rt: &RichText| rt.facts().has_async;
    match block {
        RichBlock::MathBlock { .. } => true,
        RichBlock::CodeBlock { .. } => block.is_mermaid() || block.is_whiteboard(),
        RichBlock::HtmlBlock { html, .. } => {
            contains_ascii_ci(html, "<img")
                || contains_ascii_ci(html, "<picture")
                || contains_ascii_ci(html, "<source")
                || contains_ascii_ci(html, "<svg")
        }
        RichBlock::Table { headers, rows, .. } => {
            headers.iter().chain(rows.iter().flatten()).any(text_async)
        }
        _ => block.rich_text().is_some_and(text_async),
    }
}

/// 没量过的块的粗估高度（只影响第一帧之前的滚动条和跳转估算；没量过的块在进入虚拟窗口后会实测更新）。
pub(super) fn estimate_block_height(block: &RichBlock, line_height: f32) -> f32 {
    if let Some(src) = block.video_src() {
        return if crate::media::video_player::is_audio_extension_uri(&src) {
            128.0
        } else {
            410.0
        };
    }
    let has_img = |rt: &RichText| rt.facts().has_image_hint;
    match block {
        RichBlock::CodeBlock { .. } if block.is_mermaid() => 320.0,
        RichBlock::CodeBlock { .. } if block.is_whiteboard() => 300.0,
        RichBlock::CodeBlock { code, .. } => 58.0 + code.lines().count().max(1) as f32 * 20.0,
        RichBlock::Table { headers, rows, .. } => {
            let mut h = 20.0 + if headers.iter().any(has_img) { 200.0 } else { 41.0 };
            for row in rows {
                h += if row.iter().any(has_img) { 220.0 } else { 41.0 };
            }
            h
        }
        RichBlock::MathBlock { .. } => 80.0,
        RichBlock::HtmlBlock { html, .. } => {
            if contains_ascii_ci(html, "100%") && contains_ascii_ci(html, "<img") {
                360.0
            } else if contains_ascii_ci(html, "<img") || contains_ascii_ci(html, "<picture") {
                84.0
            } else {
                10.0 + html.lines().count().clamp(1, 6) as f32 * line_height
            }
        }
        RichBlock::ThematicBreak { .. } => 28.0,
        _ => {
            if block.rich_text().is_some_and(has_img) {
                return 340.0;
            }
            // 用字节长度与显式换行粗估行数（零解析、按源码缓存），避免冷启动或改窗宽时触发全文档 to_mdast
            let est_lines = block.rich_text().map_or(1.0f32, |rt| rt.facts().est_lines);
            10.0 + est_lines * line_height
        }
    }
}

/// 块的上下外边距（px）。画块时用它，量高度时也用它，两边必须一致。
/// Mermaid 卡片、视频卡片和目录不走普通段落间距，它们自己的外边距也写在这里。
/// 进出引用块时多留的空白：引用不和前后的列表、表格挤在一起
const QUOTE_EDGE: f32 = 6.0;

/// 第 `i` 块是不是一段引用的开头 / 结尾（前 / 后一块不在引用里）
pub(super) fn quote_edges(doc: &RichDoc, i: usize) -> (bool, bool) {
    let quoted = |k: usize| {
        matches!(doc.blocks.get(k), Some(RichBlock::Blockquote { .. })) || doc.nest_of(k).contains(&Ctn::Quote)
    };
    if !quoted(i) {
        return (false, false);
    }
    (i > 0 && !quoted(i - 1), i + 1 < doc.blocks.len() && !quoted(i + 1))
}

/// 第 `i` 块在文档流里的上下外边距：块本身的边距，加上列表子内容紧贴排布与进出引用的空白
pub(super) fn flow_margins(doc: &RichDoc, i: usize) -> (f32, f32) {
    let Some(block) = doc.blocks.get(i) else {
        return (0.0, 0.0);
    };
    let (mut mt, mut mb) = if matches!(block, RichBlock::Paragraph { .. })
        && matches!(doc.nest_of(i).last(), Some(Ctn::Item(_)))
    {
        // 列表项下的子内容段落：比顶层正文段落更紧凑，视觉上归属父列表项（与 Typora 列表子段一致）
        (2.0, 4.0)
    } else {
        block_margins(block)
    };
    let (first, last) = quote_edges(doc, i);
    if first {
        mt += QUOTE_EDGE;
    }
    if last {
        mb += QUOTE_EDGE;
    }
    (mt, mb)
}

/// 分割线行的高度：与左侧块手柄（24px + 边框）同高，让手柄整个落在行内
pub(super) const RULE_ROW_HEIGHT: f32 = 26.0;
/// 分割线上下外边距：原先 20px 外边距 + 约 2px 的线，现在行本身撑高后相应扣掉
const RULE_MARGIN: f32 = 20.0 - (RULE_ROW_HEIGHT - 2.0) / 2.0;

pub(super) fn block_margins(block: &RichBlock) -> (f32, f32) {
    if block.video_src().is_some() {
        return (8.0, 10.0);
    }
    match block {
        RichBlock::CodeBlock { .. } if block.is_mermaid() || block.is_whiteboard() => (8.0, 8.0),
        RichBlock::Toc { .. } => (6.0, 10.0),
        RichBlock::Heading { level: 1, .. } => (22.0, 10.0),
        RichBlock::Heading { level: 2, .. } => (20.0, 8.0),
        RichBlock::Heading { .. } => (14.0, 4.0),
        RichBlock::BulletListItem { .. }
        | RichBlock::OrderedListItem { .. }
        | RichBlock::TaskListItem { .. } => (2.0, 2.0),
        RichBlock::CodeBlock { .. } | RichBlock::Table { .. } => (8.0, 10.0),
        // 行高 RULE_ROW_HEIGHT（线居中）已经占掉一部分间距，上下各少 (行高 - 2) / 2，视觉间距不变
        RichBlock::ThematicBreak { .. } => (RULE_MARGIN, RULE_MARGIN),
        _ => (4.0, 8.0),
    }
}

/// 表格工具条的四个操作。
#[derive(Clone, Copy)]
pub(super) enum TableEdit {
    RowAbove,
    RowBelow,
    ColLeft,
    ColRight,
    RemoveRow,
    RemoveCol,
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
