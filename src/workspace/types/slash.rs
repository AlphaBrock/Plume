//! 斜杠菜单的全部命令、分组和菜单状态。

use crate::markdown::richtext::LeafAddr;
use crate::markdown::style::AlertKind;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum SlashKind {
    Paragraph,
    Heading(u8),
    Bullet,
    Ordered,
    Task,
    Quote,
    /// 统一「提示块 >」子菜单入口（包含 NOTE / TIP / IMPORTANT / WARNING / CAUTION 与自定义表情提示块）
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
    VoiceDictation,
}

pub(in crate::workspace) struct SlashSpec {
    pub(in crate::workspace) kind: SlashKind,
    pub(in crate::workspace) icon: &'static str,
    /// 彩色列表图标颜色
    pub(in crate::workspace) color: u32,
    pub(in crate::workspace) keywords: &'static [&'static str],
}

pub(in crate::workspace) const SLASH_SPECS: &[SlashSpec] = &[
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
        keywords: &["callout", "alert", "highlight", "tishikuai", "tsk", "gaoliangkuai", "glk", "提示块", "高亮块"],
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
    // 25..30：提示块子项（空查询折叠在「提示块 >」子菜单内，输入关键字时可直接搜索命中）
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
        keywords: &["callout", "emoji", "custom", "tishikuai", "gaoliangkuai", "表情提示块", "表情高亮块", "自定义高亮块"],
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
    // 33：离线语音听写（tinyasr）
    SlashSpec {
        kind: SlashKind::VoiceDictation,
        icon: "icons/mic.svg",
        color: 0x006cca,
        keywords: &["voice", "dictate", "dictation", "mic", "asr", "speech", "yuyin", "yy", "tingxie", "tx", "语音", "听写", "语音输入"],
    },
];

/// 空查询时顶部 6 列「基础」图标网格（2 行 × 6 列 = 12 项，整齐紧凑）
pub(in crate::workspace) const SLASH_GRID_INDICES: &[usize] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
pub(in crate::workspace) const SLASH_GRID_COLS: usize = 6;
/// 空查询时下方「常用」彩色列表（表格、提示块子菜单、表情符号、图片、视频等常用 Markdown 元素）
pub(in crate::workspace) const SLASH_COMMON_INDICES: &[usize] = &[12, 13, 14, 15, 16, 31, 10, 32, 33, 17, 18, 19, 20, 21, 22, 23, 24];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum SlashSub {
    TableSize,
    Callout,
}

#[derive(Clone)]
pub(in crate::workspace) struct SlashMenuState {
    pub(in crate::workspace) addr: LeafAddr,
    /// `/` 字符所在字节偏移；若是通过左侧 `+` 手柄打开，则为 `None`（不删除正文字符）。
    pub(in crate::workspace) trigger_offset: Option<usize>,
    pub(in crate::workspace) query: String,
    pub(in crate::workspace) selected: usize,
    pub(in crate::workspace) sub: Option<SlashSub>,
    pub(in crate::workspace) table_hover: Option<(usize, usize)>,
}
