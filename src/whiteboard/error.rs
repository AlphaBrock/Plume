//! 白板模块统一错误类型：业务与后台线程只产出结构化 `WbError`，
//! 界面层再统一通过 `Locale` 翻译为当前语言文案，消除硬编码中英文字符串。

use crate::ui::i18n::Locale;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WbError {
    InvalidData,
    EmptyCanvas,
    RasterizeFailed,
    FileNotFound,
    NoEmbeddedScene,
    HttpStatus(u16),
    Network(String),
    PicGoFailed(String),
    PicGoNoUrl,
    ClipboardFailed(String),
    FontSizeInvalid,
    FontFormatInvalid,
    FontChecksumMismatch,
    DataDirUnavailable,
    FontDownloadFailed(String),
    FontDownloadCancelled,
    #[allow(dead_code)] // 仅在非 Windows 平台分支构造
    UnsupportedPlatform,
    Io(String),
}

impl WbError {
    pub fn display(&self, locale: Locale) -> String {
        match self {
            Self::InvalidData => locale.text("wb_err_invalid_data").to_string(),
            Self::EmptyCanvas => locale.text("wb_err_empty_canvas").to_string(),
            Self::RasterizeFailed => locale.text("wb_err_rasterize_failed").to_string(),
            Self::FileNotFound => locale.text("wb_err_file_not_found").to_string(),
            Self::NoEmbeddedScene => locale.text("wb_err_no_embedded_scene").to_string(),
            Self::HttpStatus(code) => locale.format("wb_err_http_status", "status", code),
            Self::Network(detail) => locale.format("wb_err_network", "detail", detail),
            Self::PicGoFailed(detail) => locale.format("wb_err_picgo_failed", "detail", detail),
            Self::PicGoNoUrl => locale.text("wb_err_picgo_no_url").to_string(),
            Self::ClipboardFailed(detail) => locale.format("wb_err_clipboard_failed", "detail", detail),
            Self::FontSizeInvalid => locale.text("wb_err_font_size_invalid").to_string(),
            Self::FontFormatInvalid => locale.text("wb_err_font_format_invalid").to_string(),
            Self::FontChecksumMismatch => locale.text("wb_err_font_checksum_mismatch").to_string(),
            Self::DataDirUnavailable => locale.text("wb_err_data_dir_unavailable").to_string(),
            Self::FontDownloadFailed(detail) => locale.format("wb_err_font_download_failed", "detail", detail),
            Self::FontDownloadCancelled => locale.text("wb_err_font_download_cancelled").to_string(),
            Self::UnsupportedPlatform => locale.text("wb_err_unsupported_platform").to_string(),
            Self::Io(detail) => locale.format("wb_err_io", "detail", detail),
        }
    }
}

impl From<std::io::Error> for WbError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}
