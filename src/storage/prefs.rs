//! 应用偏好设置持久化（`%APPDATA%/Plume/settings.json`），文件损坏时自动回退默认值。

use std::fs;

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
    pub font_size: f32,
    pub wide_paper: bool,
    /// 换了存储字段名：旧配置里默认存下的 `format_bar_open: true` 不再生效，大家都从收起开始
    #[serde(rename = "show_format_bar")]
    pub format_bar_open: bool,
    /// 主页卡片/列表视图偏好
    pub home_grid: bool,
    pub home_sort: HomeSort,
    pub home_sort_desc: bool,
    /// 上次打开着的标签（文件路径）和当前标签下标，下次启动恢复
    pub open_tabs: Vec<String>,
    pub active_tab: usize,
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
            font_size: 15.5,
            wide_paper: false,
            format_bar_open: false,
            home_grid: true,
            home_sort: HomeSort::Modified,
            home_sort_desc: true,
            open_tabs: Vec::new(),
            active_tab: 0,
        }
    }
}

impl WorkspacePrefs {
    pub fn record_recent(&mut self, path: &str) {
        self.recent_files.retain(|existing| existing != path);
        self.recent_files.insert(0, path.to_string());
        self.recent_files.truncate(MAX_RECENT_FILES);
    }

    pub fn add_workspace(&mut self, path: &str) {
        let norm = path.trim();
        if norm.is_empty() {
            return;
        }
        self.workspaces
            .retain(|existing| !existing.eq_ignore_ascii_case(norm));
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
    let Ok(raw) = fs::read_to_string(path) else {
        return WorkspacePrefs::default();
    };
    let mut prefs: WorkspacePrefs = serde_json::from_str(&raw).unwrap_or_default();
    prefs
        .recent_emojis
        .retain(|g| crate::markdown::emoji::is_renderable_glyph(g));
    prefs
}

pub fn save_prefs(prefs: &WorkspacePrefs) {
    let Some(path) = data_dir().map(|d| d.join("settings.json")) else {
        return;
    };
    if let Ok(json) = serde_json::to_string_pretty(prefs) {
        let _ = fileio::write_atomic(&path, json.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        prefs.add_workspace("c:/docs/a");
        assert_eq!(prefs.workspaces.len(), 2);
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
