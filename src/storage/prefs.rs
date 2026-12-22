//! 应用偏好设置持久化（`%APPDATA%/Plume/settings.json`），文件损坏时自动回退默认值。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::data_dir;
use super::fileio;
use super::home::HomeSort;

const MAX_RECENT_FILES: usize = 12;
const MAX_WORKSPACES: usize = 16;
const MAX_RECENT_EMOJIS: usize = 20;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

/// 界面缩放适配模式（针对高分屏/笔记本 OS 缩放过大的情况提供实时缩放适配）。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UiScalePreference {
    /// 智能适配：系统缩放 ≤ 125% 时保持原生，> 125% 时自动收敛多余缩放，避免笔记本界面偏大
    #[default]
    Auto,
    /// 完全跟随操作系统 DPI 缩放
    System,
    /// 在系统缩放基础上按 90% 显示
    Compact90,
    /// 在系统缩放基础上按 80% 显示
    Compact80,
    /// 在系统缩放基础上按 110% 显示
    Large110,
}

impl UiScalePreference {
    /// 与底层窗口消息约定的编码：0=System, 1=Auto, 70..=150=百分比倍率。
    pub fn code(self) -> u32 {
        match self {
            Self::System => 0,
            Self::Auto => 1,
            Self::Compact90 => 90,
            Self::Compact80 => 80,
            Self::Large110 => 110,
        }
    }

    pub fn effective_scale(self, os_scale: f32) -> f32 {
        let os = os_scale.clamp(0.75, 4.0);
        match self {
            Self::System => os,
            Self::Auto => {
                if os <= 1.25 {
                    os
                } else {
                    (1.25 + (os - 1.25) * 0.5).clamp(0.75, 3.0)
                }
            }
            Self::Compact90 => (os * 0.90).clamp(0.75, 3.0),
            Self::Compact80 => (os * 0.80).clamp(0.75, 3.0),
            Self::Large110 => (os * 1.10).clamp(0.75, 3.0),
        }
    }
}

/// 编辑区正文版心宽度：标准 / 较宽 / 全宽（铺满编辑区）
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PageWidth {
    #[default]
    Standard,
    Wide,
    Full,
}

impl PageWidth {
    pub const ALL: [Self; 3] = [Self::Standard, Self::Wide, Self::Full];
}

/// 插入图片时的处理动作（参考 Typora 图像偏好）
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImageInsertAction {
    /// 无特殊操作（本地文件保留原路径，剪贴板截图存入默认图片库）
    #[default]
    NoAction,
    /// 复制图片到当前文档所在文件夹（`./`）
    CopyToCurrentFolder,
    /// 复制图片到 `./assets` 文件夹
    CopyToAssets,
    /// 复制图片到 `./${filename}.assets` 文件夹
    CopyToFilenameAssets,
    /// 调用图床服务上传图片（目前支持 PicGo app）
    Upload,
    /// 复制图片到用户指定路径（支持 `${filename}` 变量）
    CopyToCustomPath,
}

/// 图片上传服务类型（目前仅提供 PicGo app）
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImageUploaderKind {
    #[default]
    PicGoApp,
}

/// 新建文件的默认换行符风格（Windows 默认 CRLF，其他平台默认 LF）
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DefaultLineEnding {
    #[cfg_attr(not(windows), default)]
    Lf,
    #[cfg_attr(windows, default)]
    Crlf,
}

/// AI 工具接入：哪些操作要先在 Plume 里确认（设计文档 7.4）
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentConfirmLevel {
    /// 都不用确认
    Relaxed,
    /// 删除要确认
    #[default]
    Standard,
    /// 重命名和删除要确认
    Cautious,
    /// 所有写操作都要确认
    Always,
}

impl AgentConfirmLevel {
    pub const ALL: [Self; 4] = [Self::Relaxed, Self::Standard, Self::Cautious, Self::Always];

    /// 这个工具在这一级别下要不要先确认
    pub fn requires(self, tool: &str) -> bool {
        match tool {
            "delete_doc" => self != Self::Relaxed,
            "rename_doc" => matches!(self, Self::Cautious | Self::Always),
            "create_doc" | "edit_doc" | "replace_text" | "append_doc" => self == Self::Always,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspacePrefs {
    /// 外观主题偏好：跟随系统 / 浅色 / 深色
    pub theme_mode: ThemePreference,
    /// 界面缩放适配偏好：智能适配 / 跟随系统 / 90% / 80% / 110%
    pub ui_scale: UiScalePreference,
    /// 界面语言偏好：`None` 跟随系统，`"zh_CN"` / `"en_US"` 为用户手动选择
    pub language: Option<String>,
    pub last_folder: Option<String>,
    /// 主页侧边栏工作区目录列表（支持多工作区切换与随时移除）
    pub workspaces: Vec<String>,
    /// 最近使用的 Emoji 列表（表情选择器顶部「最近」分组）
    pub recent_emojis: Vec<String>,
    pub recent_files: Vec<String>,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    pub focus_mode: bool,
    pub typewriter_mode: bool,
    /// 在打字机模式下始终保持光标位于视口正中
    pub typewriter_keep_center: bool,
    pub font_size: f32,
    /// 正文版心宽度；旧版 `wide_paper: true` 在 [`load_prefs`] 里迁移为 `Wide`
    pub page_width: PageWidth,
    /// 换了存储字段名：旧配置里默认存下的 `format_bar_open: true` 不再生效，大家都从收起开始
    #[serde(rename = "show_format_bar")]
    pub format_bar_open: bool,
    /// 默认缩进空格数（2 或 4）
    pub default_indent: u8,
    /// 引用和嵌套列表对齐缩进
    pub align_indent: bool,
    /// 自动配对括号和引号
    pub auto_pair_brackets: bool,
    /// 自动配对 Markdown 行内符号（`*` / `_` / `` ` `` / `~` / `$` / `=`）
    pub auto_pair_markdown: bool,
    /// 输入 `:keyword` 时开启 Emoji 自动补全
    pub emoji_autocomplete: bool,
    /// 即时渲染：在当前聚焦块显示 Markdown 块级前缀（如 `#`、`##`、`>` 等）
    pub show_block_markdown_source: bool,
    /// 默认复制行为：复制选中纯文本时输出 Markdown 源码
    pub copy_markdown_by_default: bool,
    /// 复制或剪切时若无选区，则复制或剪切光标所在整行/块
    pub copy_cut_line_without_selection: bool,
    /// 粘贴网页、Word 等带格式的内容时（剪贴板里有 HTML），转换成 Markdown
    pub paste_convert_html: bool,
    /// 新建文档默认换行符（LF / CRLF）
    pub default_line_ending: DefaultLineEnding,
    /// 图像：插入图片时的动作
    pub image_insert_action: ImageInsertAction,
    /// 图像：自定义复制目标路径（仅 `CopyToCustomPath` 时生效，支持 `${filename}`）
    pub image_custom_path: String,
    /// 图像语法偏好：优先使用相对路径
    pub image_prefer_relative: bool,
    /// 图像语法偏好：为相对路径添加 `./`
    pub image_prepend_dot_slash: bool,
    /// 图像语法偏好：插入时自动转义图片 URL
    pub image_escape_url: bool,
    /// 图像上传服务
    pub image_uploader: ImageUploaderKind,
    /// PicGo (app) 可执行文件路径
    pub picgo_path: String,
    /// 主页卡片/列表视图偏好
    pub home_grid: bool,
    pub home_sort: HomeSort,
    pub home_sort_desc: bool,
    /// 上次打开着的标签（文件路径）和当前标签下标，下次启动恢复
    pub open_tabs: Vec<String>,
    pub active_tab: usize,
    /// 允许 AI 工具通过 MCP 连接（默认关闭，设计文档 9.3）
    pub agent_enabled: bool,
    /// 哪些 AI 操作要先在 Plume 里确认
    pub agent_confirm: AgentConfirmLevel,
    /// 严格模式：文档有未保存的修改时拒绝 AI 修改它（默认只改编辑器里的内容、不保存）
    pub agent_strict_unsaved: bool,
    /// 上次看 AI 面板的时间（Unix 毫秒），用来提示“离线期间 AI 改了几个文件”
    pub agent_seen_ms: u64,
    /// 右侧 AI 面板展开着（默认收起）
    pub agent_panel_open: bool,
    /// 这份设置上次与磁盘同步（读入或写出）时的内容，保存时据此只写自己改过的项，见 [`save_prefs`]
    #[serde(skip)]
    synced: SyncedSnapshot,
}

/// 设置上次同步时的 JSON 快照（不参与序列化；克隆时一起带上）
#[derive(Debug, Default)]
struct SyncedSnapshot(std::sync::Mutex<Option<serde_json::Map<String, serde_json::Value>>>);

impl Clone for SyncedSnapshot {
    fn clone(&self) -> Self {
        Self(std::sync::Mutex::new(self.get()))
    }
}

impl SyncedSnapshot {
    fn get(&self) -> Option<serde_json::Map<String, serde_json::Value>> {
        self.0.lock().map(|g| g.clone()).unwrap_or_default()
    }

    fn set(&self, snapshot: serde_json::Map<String, serde_json::Value>) {
        if let Ok(mut g) = self.0.lock() {
            *g = Some(snapshot);
        }
    }
}

impl Default for WorkspacePrefs {
    fn default() -> Self {
        Self {
            theme_mode: ThemePreference::System,
            ui_scale: UiScalePreference::Auto,
            language: None,
            last_folder: None,
            workspaces: Vec::new(),
            recent_emojis: Vec::new(),
            recent_files: Vec::new(),
            sidebar_open: true,
            sidebar_width: 264.0,
            focus_mode: false,
            typewriter_mode: false,
            typewriter_keep_center: true,
            font_size: 15.5,
            page_width: PageWidth::Standard,
            format_bar_open: false,
            default_indent: 2,
            align_indent: false,
            auto_pair_brackets: true,
            auto_pair_markdown: false,
            emoji_autocomplete: true,
            show_block_markdown_source: false,
            copy_markdown_by_default: false,
            copy_cut_line_without_selection: false,
            paste_convert_html: true,
            default_line_ending: DefaultLineEnding::default(),
            image_insert_action: ImageInsertAction::NoAction,
            image_custom_path: String::new(),
            image_prefer_relative: false,
            image_prepend_dot_slash: false,
            image_escape_url: true,
            image_uploader: ImageUploaderKind::PicGoApp,
            picgo_path: String::new(),
            home_grid: true,
            home_sort: HomeSort::Modified,
            home_sort_desc: true,
            open_tabs: Vec::new(),
            active_tab: 0,
            agent_enabled: false,
            agent_confirm: AgentConfirmLevel::Standard,
            agent_strict_unsaved: false,
            agent_seen_ms: 0,
            agent_panel_open: false,
            synced: SyncedSnapshot::default(),
        }
    }
}

impl WorkspacePrefs {
    pub fn record_recent(&mut self, path: &str) {
        self.recent_files.retain(|existing| existing != path);
        self.recent_files.insert(0, path.to_string());
        self.recent_files.truncate(MAX_RECENT_FILES);
    }

    /// 登记工作区：新的排在最前面，已经登记过的留在原来的位置（切换工作区时列表顺序不变）
    pub fn add_workspace(&mut self, path: &str) {
        let norm = path.trim();
        if norm.is_empty() || self.workspaces.iter().any(|w| w.eq_ignore_ascii_case(norm)) {
            return;
        }
        self.workspaces.insert(0, norm.to_string());
        self.workspaces.truncate(MAX_WORKSPACES);
    }

    pub fn remove_workspace(&mut self, path: &str) -> bool {
        let before = self.workspaces.len();
        self.workspaces
            .retain(|existing| !existing.eq_ignore_ascii_case(path));
        self.workspaces.len() != before
    }

    pub fn record_emoji(&mut self, glyph: &str) {
        let g = glyph.trim();
        if g.is_empty() || !crate::markdown::emoji::is_renderable_glyph(g) {
            return;
        }
        self.recent_emojis.retain(|existing| existing != g);
        self.recent_emojis.insert(0, g.to_string());
        self.recent_emojis.truncate(MAX_RECENT_EMOJIS);
    }
}

pub fn load_prefs() -> WorkspacePrefs {
    let Some(path) = data_dir().map(|d| d.join("settings.json")) else {
        return WorkspacePrefs::default();
    };
    let Some(raw) = WRITER.latest(&path) else {
        return WorkspacePrefs::default();
    };
    let mut prefs: WorkspacePrefs = serde_json::from_str(&raw).unwrap_or_default();
    migrate_legacy_page_width(&mut prefs, &raw);
    prefs
        .recent_emojis
        .retain(|g| crate::markdown::emoji::is_renderable_glyph(g));
    if let Some(snapshot) = prefs_object(&prefs) {
        prefs.synced.set(snapshot);
    }
    prefs
}

/// 旧版只有「宽屏页宽」开关（`wide_paper`），没写过 `page_width` 时据此迁移为较宽
fn migrate_legacy_page_width(prefs: &mut WorkspacePrefs, raw: &str) {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(raw) else {
        return;
    };
    if !map.contains_key("page_width")
        && map.get("wide_paper").and_then(serde_json::Value::as_bool) == Some(true)
    {
        prefs.page_width = PageWidth::Wide;
    }
}

/// 保存设置。每个窗口各持一份设置，以前整份写盘，后写的窗口会把别的窗口改过的设置冲掉；
/// 现在只把这份设置自上次同步以来改过的顶层项合并进磁盘上的最新内容，其余项保留磁盘上的值。
pub fn save_prefs(prefs: &WorkspacePrefs) {
    let Some(path) = data_dir().map(|d| d.join("settings.json")) else {
        return;
    };
    let on_disk = WRITER.latest(&path);
    let merged = merge_changed_prefs(prefs, on_disk.as_deref());
    if let Ok(json) = serde_json::to_string_pretty(&serde_json::Value::Object(merged.clone())) {
        // 内容没变就不写：写盘要等数据落到磁盘上，切标签时会卡一下
        if on_disk.as_deref() == Some(json.as_str()) {
            prefs.synced.set(merged);
            return;
        }
        WRITER.write(path, json);
        prefs.synced.set(merged);
    }
}

/// 等排着队的设置写完。退出前、把程序交给新版本前调用。
pub fn flush_prefs() {
    WRITER.flush();
}

static WRITER: BackgroundWriter = BackgroundWriter::new();

/// 在后台写一个文件。写盘要等数据真正落到磁盘上，慢的硬盘上要几十毫秒，不能让切标签、点开关跟着等。
/// 连着写几次时只写最后一次的内容；没写完之前读到的也是最后一次的内容。
struct BackgroundWriter {
    /// 还没写完的内容；有值时后台线程正在跑
    pending: Mutex<Option<String>>,
    idle: Condvar,
}

impl BackgroundWriter {
    const fn new() -> Self {
        Self { pending: Mutex::new(None), idle: Condvar::new() }
    }

    fn pending(&self) -> MutexGuard<'_, Option<String>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 文件现在的内容，包括还没写完的。
    fn latest(&self, path: &Path) -> Option<String> {
        self.pending().clone().or_else(|| fs::read_to_string(path).ok())
    }

    fn write(&'static self, path: PathBuf, content: String) {
        if self.pending().replace(content).is_some() {
            // 线程还在写，写完手上的会接着写这份
            return;
        }
        let work = move || {
            loop {
                // 单独取出来：写盘时不能还锁着，界面要读
                let content = self.pending().clone();
                let Some(content) = content else {
                    return;
                };
                let _ = fileio::write_atomic(&path, content.as_bytes());
                let mut pending = self.pending();
                if pending.as_ref() == Some(&content) {
                    *pending = None;
                    self.idle.notify_all();
                    // 在锁里判断完就退出，后来的写入会另开线程
                    return;
                }
            }
        };
        if std::thread::Builder::new().name("plume-prefs".into()).spawn(work.clone()).is_err() {
            work();
        }
    }

    fn flush(&self) {
        // 磁盘卡死时也不能让程序退不出去
        let _ = self.idle.wait_timeout_while(self.pending(), Duration::from_secs(5), |pending| pending.is_some());
    }
}

fn prefs_object(prefs: &WorkspacePrefs) -> Option<serde_json::Map<String, serde_json::Value>> {
    match serde_json::to_value(prefs) {
        Ok(serde_json::Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// 以磁盘上的设置为底，覆盖上这份设置自上次同步以来改过的顶层项（没同步过就整份覆盖）
fn merge_changed_prefs(
    prefs: &WorkspacePrefs,
    on_disk: Option<&str>,
) -> serde_json::Map<String, serde_json::Value> {
    let current = prefs_object(prefs).unwrap_or_default();
    let disk = on_disk
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|v| match v {
            serde_json::Value::Object(map) => Some(map),
            _ => None,
        });
    let (Some(mut merged), Some(base)) = (disk, prefs.synced.get()) else {
        return current;
    };
    for (key, value) in current {
        if base.get(&key) != Some(&value) {
            merged.insert(key, value);
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_writes_keep_the_last_content_and_flush_waits() {
        static WRITER: BackgroundWriter = BackgroundWriter::new();
        let path = std::env::temp_dir().join(format!("plume-prefs-{}.json", std::process::id()));
        for n in 0..50 {
            WRITER.write(path.clone(), n.to_string());
            // 还没写完时读到的也是刚存的
            assert_eq!(WRITER.latest(&path), Some(n.to_string()));
        }
        WRITER.flush();
        assert_eq!(fs::read_to_string(&path).unwrap(), "49");
        assert_eq!(WRITER.latest(&path).as_deref(), Some("49"));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn legacy_wide_paper_migrates_to_wide_page_width() {
        let load = |raw: &str| {
            let mut prefs: WorkspacePrefs = serde_json::from_str(raw).unwrap();
            migrate_legacy_page_width(&mut prefs, raw);
            prefs.page_width
        };
        assert_eq!(load(r#"{"wide_paper": true}"#), PageWidth::Wide);
        assert_eq!(load(r#"{"wide_paper": false}"#), PageWidth::Standard);
        assert_eq!(load(r#"{"wide_paper": true, "page_width": "full"}"#), PageWidth::Full);
        assert_eq!(load(r#"{"page_width": "standard"}"#), PageWidth::Standard);
    }

    /// 两个窗口各持一份设置：各自改不同的项、先后保存，谁也不冲掉谁的修改
    #[test]
    fn saving_merges_only_changed_fields_over_disk_state() {
        let initial = serde_json::to_string(&WorkspacePrefs::default()).unwrap();
        let load = |raw: &str| {
            let prefs: WorkspacePrefs = serde_json::from_str(raw).unwrap();
            prefs.synced.set(prefs_object(&prefs).unwrap());
            prefs
        };
        let mut window_a = load(&initial);
        let mut window_b = load(&initial);

        window_a.focus_mode = true;
        let disk_after_a = merge_changed_prefs(&window_a, Some(&initial));
        window_a.synced.set(disk_after_a.clone());
        let disk_after_a = serde_json::to_string(&disk_after_a).unwrap();

        window_b.sidebar_width = 300.0;
        let disk_after_b = merge_changed_prefs(&window_b, Some(&disk_after_a));
        let reloaded: WorkspacePrefs =
            serde_json::from_value(serde_json::Value::Object(disk_after_b)).unwrap();
        assert!(reloaded.focus_mode, "window B must not revert window A's change");
        assert_eq!(reloaded.sidebar_width, 300.0);

        // 没同步过（磁盘文件缺失/损坏）就整份写出
        let fresh = WorkspacePrefs { typewriter_mode: true, ..Default::default() };
        let written = merge_changed_prefs(&fresh, None);
        assert_eq!(written.get("typewriter_mode"), Some(&serde_json::Value::Bool(true)));
    }

    #[test]
    fn recent_files_deduplicates_and_caps() {
        let mut prefs = WorkspacePrefs::default();
        for i in 0..20 {
            prefs.record_recent(&format!("C:/notes/{i}.md"));
        }
        assert_eq!(prefs.recent_files.len(), MAX_RECENT_FILES);
        prefs.record_recent("C:/notes/10.md");
        assert_eq!(prefs.recent_files[0], "C:/notes/10.md");
        assert_eq!(prefs.recent_files.len(), MAX_RECENT_FILES);
    }

    #[test]
    fn workspaces_add_remove_and_recent_emojis_work() {
        let mut prefs = WorkspacePrefs::default();
        prefs.add_workspace("C:/Docs/A");
        prefs.add_workspace("C:/Docs/B");
        // 再次切到已登记的工作区，顺序不变
        prefs.add_workspace("c:/docs/a");
        assert_eq!(prefs.workspaces, vec!["C:/Docs/B".to_string(), "C:/Docs/A".to_string()]);
        assert!(prefs.remove_workspace("C:/DOCS/A"));
        assert_eq!(prefs.workspaces, vec!["C:/Docs/B".to_string()]);
        assert!(!prefs.remove_workspace("C:/Docs/Nonexistent"));

        prefs.record_emoji("🔥");
        prefs.record_emoji("🚀");
        prefs.record_emoji("🔥");
        assert_eq!(prefs.recent_emojis, vec!["🔥".to_string(), "🚀".to_string()]);
    }

    #[test]
    fn ui_scale_auto_dampens_high_os_dpi_and_preserves_standard_dpi() {
        assert!((UiScalePreference::Auto.effective_scale(1.0) - 1.0).abs() < 1e-4);
        assert!((UiScalePreference::Auto.effective_scale(1.25) - 1.25).abs() < 1e-4);
        assert!((UiScalePreference::Auto.effective_scale(1.5) - 1.375).abs() < 1e-4);
        assert!((UiScalePreference::Auto.effective_scale(1.75) - 1.5).abs() < 1e-4);
        assert!((UiScalePreference::Auto.effective_scale(2.0) - 1.625).abs() < 1e-4);
        assert!((UiScalePreference::System.effective_scale(1.5) - 1.5).abs() < 1e-4);
        assert!((UiScalePreference::Compact80.effective_scale(1.5) - 1.2).abs() < 1e-4);
    }
}
