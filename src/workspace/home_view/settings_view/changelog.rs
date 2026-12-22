//! 内置更新日志：解析 `CHANGELOG.md` 的版本、分节和行内样式，画成带样式的文字。

use std::ops::Range;
use std::sync::OnceLock;

use gpui_kit::{
    AnyElement, FontWeight, HighlightStyle, Hsla, IntoElement, ParentElement, StyledText, div, rgb,
    rgba,
};

use crate::ui::theme::Palette;

const EMBEDDED_CHANGELOG_EN: &str = include_str!("../../../../CHANGELOG.md");
const EMBEDDED_CHANGELOG_ZH: &str = include_str!("../../../../CHANGELOG.zh-CN.md");

pub(super) fn parsed_changelog(locale: crate::ui::i18n::Locale) -> &'static [ChangelogRelease] {
    static EN: OnceLock<Vec<ChangelogRelease>> = OnceLock::new();
    static ZH: OnceLock<Vec<ChangelogRelease>> = OnceLock::new();
    match locale {
        crate::ui::i18n::Locale::Chinese => {
            ZH.get_or_init(|| parse_changelog_releases(EMBEDDED_CHANGELOG_ZH))
        }
        crate::ui::i18n::Locale::English => {
            EN.get_or_init(|| parse_changelog_releases(EMBEDDED_CHANGELOG_EN))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChangelogSection {
    pub(super) title: String,
    pub(super) items: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChangelogRelease {
    pub(super) version: String,
    pub(super) date: Option<String>,
    pub(super) sections: Vec<ChangelogSection>,
}

/// 解析仓库根目录 `CHANGELOG.md`（Keep a Changelog 格式：`## [0.3.1] - 2026-12-04` + `### 分组` + `- 条目`），
/// 供关于页版本说明弹窗直接按多版本时间线展示，后续迭代只需追加 `CHANGELOG.md` 即可自动呈现。
/// 还没发布的 `## [Unreleased]` / `## [未发布]` 一节整段跳过，不在版本说明里显示。
fn parse_changelog_releases(md: &str) -> Vec<ChangelogRelease> {
    let mut releases: Vec<ChangelogRelease> = Vec::new();
    let mut in_unreleased = false;
    for raw_line in md.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("## ") {
            let rest = rest.trim();
            let (ver_part, date_part) = match rest.split_once(" - ") {
                Some((v, d)) => (v.trim(), Some(d.trim().to_string()).filter(|s| !s.is_empty())),
                None => (rest, None),
            };
            let version = ver_part
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_start_matches(['v', 'V'])
                .trim()
                .to_string();
            in_unreleased = version.eq_ignore_ascii_case("unreleased") || version == "未发布";
            if !version.is_empty() && !in_unreleased {
                releases.push(ChangelogRelease {
                    version,
                    date: date_part,
                    sections: Vec::new(),
                });
            }
            continue;
        }
        if in_unreleased {
            continue;
        }
        let Some(current) = releases.last_mut() else {
            continue;
        };
        if let Some(sec_title) = line.strip_prefix("### ") {
            let title = sec_title.trim().to_string();
            if !title.is_empty() {
                current.sections.push(ChangelogSection {
                    title,
                    items: Vec::new(),
                });
            }
            continue;
        }
        if let Some(item) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("• "))
        {
            let text = item.trim().to_string();
            if !text.is_empty() {
                if current.sections.is_empty() {
                    current.sections.push(ChangelogSection {
                        title: String::new(),
                        items: Vec::new(),
                    });
                }
                if let Some(sec) = current.sections.last_mut() {
                    sec.items.push(text);
                }
            }
        }
    }
    releases
}

/// 将条目中的 `**重点前缀**：正文` 拆分为 `(标题前缀, 其余正文)`，保留行内 `` `code` `` 供精细渲染。
pub(super) fn split_changelog_bullet(text: &str) -> (Option<String>, String) {
    if let Some(rest) = text.strip_prefix("**")
        && let Some(end) = rest.find("**")
    {
        let lead = rest[..end].trim().to_string();
        let tail = rest[end + 2..]
            .trim_start_matches(['：', ':', ' '])
            .to_string();
        if !lead.is_empty() {
            return (Some(lead), tail);
        }
    }
    (None, text.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlineSpanKind {
    Code,
    Bold,
}

/// 解析更新日志条目中的行内 `` `code` `` 与 `**bold**` 片段，返回纯文本与字节高亮区间（严格按 UTF-8 字符边界切片）。
fn parse_changelog_inline(input: &str) -> (String, Vec<(Range<usize>, InlineSpanKind)>) {
    let mut out = String::with_capacity(input.len());
    let mut spans = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end) = after.find('`')
                && end > 0
            {
                let start = out.len();
                out.push_str(&after[..end]);
                let stop = out.len();
                spans.push((start..stop, InlineSpanKind::Code));
                rest = &after[end + 1..];
                continue;
            }
        } else if let Some(after) = rest.strip_prefix("**")
            && let Some(end) = after.find("**")
            && end > 0
        {
            let start = out.len();
            out.push_str(&after[..end]);
            let stop = out.len();
            spans.push((start..stop, InlineSpanKind::Bold));
            rest = &after[end + 2..];
            continue;
        }
        let mut chars = rest.chars();
        if let Some(ch) = chars.next() {
            out.push(ch);
            rest = chars.as_str();
        } else {
            break;
        }
    }
    (out, spans)
}

pub(super) fn render_changelog_styled_text(
    raw: &str,
    pal: Palette,
    dark: bool,
    base_bold: bool,
) -> AnyElement {
    let (plain, spans) = parse_changelog_inline(raw);
    if spans.is_empty() {
        return div().child(plain).into_any_element();
    }
    let code_bg: Hsla = if dark {
        rgba(0xffffff16).into()
    } else {
        rgb(0xf0f1f4).into()
    };
    let highlights: Vec<(Range<usize>, HighlightStyle)> = spans
        .into_iter()
        .map(|(range, kind)| match kind {
            InlineSpanKind::Code => (
                range,
                HighlightStyle {
                    background_color: Some(code_bg),
                    color: Some(pal.text),
                    font_weight: if base_bold {
                        Some(FontWeight::MEDIUM)
                    } else {
                        None
                    },
                    ..Default::default()
                },
            ),
            InlineSpanKind::Bold => (
                range,
                HighlightStyle {
                    font_weight: Some(FontWeight::SEMIBOLD),
                    color: Some(pal.text),
                    ..Default::default()
                },
            ),
        })
        .collect();
    StyledText::new(plain)
        .with_highlights(highlights)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changelog_parser_reads_embedded_and_multi_version_history() {
        let embedded_en = parse_changelog_releases(EMBEDDED_CHANGELOG_EN);
        let embedded_zh = parse_changelog_releases(EMBEDDED_CHANGELOG_ZH);
        assert!(!embedded_en.is_empty(), "CHANGELOG.md must contain at least one release");
        assert_eq!(embedded_en[0].version, env!("CARGO_PKG_VERSION"));
        assert!(!embedded_en[0].sections.is_empty());
        let en_versions: Vec<&str> = embedded_en.iter().map(|r| r.version.as_str()).collect();
        let zh_versions: Vec<&str> = embedded_zh.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(
            en_versions, zh_versions,
            "CHANGELOG.md and CHANGELOG.zh-CN.md must list identical release versions"
        );

        let sample = "# Changelog\n\n## [Unreleased]\n### Added\n- not yet\n\n## [0.4.0] - 2026-12-20\n### 新增功能\n- **新特性**：支持插件\n\n## [0.3.1] - 2026-12-04\n### 问题修复\n- 修复问题 A\n";
        let parsed = parse_changelog_releases(sample);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].version, "0.4.0");
        assert_eq!(parsed[0].date.as_deref(), Some("2026-12-20"));
        assert_eq!(parsed[1].version, "0.3.1");
        assert_eq!(parsed[1].sections[0].items, vec!["修复问题 A".to_string()]);
    }

    #[test]
    fn changelog_inline_parser_handles_code_bold_and_utf8() {
        let (plain, spans) = parse_changelog_inline("支持 `<font>` 与 **中文高亮** 🎉 完整渲染");
        assert_eq!(plain, "支持 <font> 与 中文高亮 🎉 完整渲染");
        assert_eq!(spans.len(), 2);
        assert_eq!(&plain[spans[0].0.clone()], "<font>");
        assert_eq!(spans[0].1, InlineSpanKind::Code);
        assert_eq!(&plain[spans[1].0.clone()], "中文高亮");
        assert_eq!(spans[1].1, InlineSpanKind::Bold);
    }
}
