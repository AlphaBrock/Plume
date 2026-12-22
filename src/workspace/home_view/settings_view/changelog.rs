//! 内置更新日志：把 `CHANGELOG.md` 解析成版本、分类和条目，行内样式也在这里一次算好。

use std::ops::Range;
use std::sync::OnceLock;

use gpui_kit::SharedString;

use crate::ui::i18n::Locale;

const EMBEDDED_CHANGELOG_EN: &str = include_str!("../../../../CHANGELOG.md");
const EMBEDDED_CHANGELOG_ZH: &str = include_str!("../../../../CHANGELOG.zh-CN.md");

pub(super) fn parsed_changelog(locale: Locale) -> &'static [ChangelogRelease] {
    static EN: OnceLock<Vec<ChangelogRelease>> = OnceLock::new();
    static ZH: OnceLock<Vec<ChangelogRelease>> = OnceLock::new();
    match locale {
        Locale::Chinese => ZH.get_or_init(|| parse_changelog_releases(EMBEDDED_CHANGELOG_ZH)),
        Locale::English => EN.get_or_init(|| parse_changelog_releases(EMBEDDED_CHANGELOG_EN)),
    }
}

/// 更新日志里的分类，决定小标题前用哪个图标
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChangeKind {
    Added,
    Improved,
    Fixed,
    Other,
}

impl ChangeKind {
    fn from_title(title: &str) -> Self {
        let lower = title.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
        if has(&["新增", "added", "feature"]) {
            Self::Added
        } else if has(&["修复", "fix", "bug"]) {
            Self::Fixed
        } else if has(&["优化", "性能", "perf", "improv"]) {
            Self::Improved
        } else {
            Self::Other
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InlineSpanKind {
    Code,
    Bold,
}

/// 去掉了 `` ` `` 和 `**` 的文字，以及它们原来包住的字节区间
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ChangelogText {
    pub(super) text: SharedString,
    pub(super) spans: Vec<(Range<usize>, InlineSpanKind)>,
}

/// 一条说明。`**标题**：正文` 拆成两部分；没有加粗标题的只有正文，只有标题的正文是空的
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChangelogItem {
    pub(super) title: Option<ChangelogText>,
    pub(super) body: ChangelogText,
}

impl ChangelogItem {
    fn parse(raw: &str) -> Self {
        let (title, body) = split_changelog_bullet(raw);
        Self {
            title: title.map(parse_changelog_inline),
            body: parse_changelog_inline(body),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChangelogSection {
    pub(super) kind: ChangeKind,
    pub(super) title: SharedString,
    pub(super) items: Vec<ChangelogItem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChangelogRelease {
    pub(super) version: String,
    pub(super) date: Option<SharedString>,
    pub(super) sections: Vec<ChangelogSection>,
}

impl ChangelogRelease {
    pub(super) fn item_count(&self) -> usize {
        self.sections.iter().map(|s| s.items.len()).sum()
    }
}

/// 解析 Keep a Changelog 格式（`## [0.3.1] - 2026-12-04`、`### 分类`、`- 条目`）。以后只要在
/// `CHANGELOG.md` 里追加，页面就会跟着显示。还没发布的 `## [Unreleased]` / `## [未发布]` 整段跳过。
fn parse_changelog_releases(md: &str) -> Vec<ChangelogRelease> {
    let mut releases: Vec<ChangelogRelease> = Vec::new();
    let mut in_unreleased = false;
    for raw_line in md.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("## ") {
            let rest = rest.trim();
            let (ver_part, date) = match rest.split_once(" - ") {
                Some((v, d)) => (v.trim(), Some(d.trim()).filter(|s| !s.is_empty())),
                None => (rest, None),
            };
            let version = ver_part
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_start_matches(['v', 'V'])
                .trim();
            in_unreleased = version.eq_ignore_ascii_case("unreleased") || version == "未发布";
            if !version.is_empty() && !in_unreleased {
                releases.push(ChangelogRelease {
                    version: version.to_string(),
                    date: date.map(|d| d.to_string().into()),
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
        if let Some(title) = line.strip_prefix("### ").map(str::trim) {
            if !title.is_empty() {
                current.sections.push(ChangelogSection {
                    kind: ChangeKind::from_title(title),
                    title: title.to_string().into(),
                    items: Vec::new(),
                });
            }
            continue;
        }
        let item = ["- ", "* ", "• "]
            .iter()
            .find_map(|marker| line.strip_prefix(marker))
            .map(str::trim)
            .filter(|text| !text.is_empty());
        if let Some(text) = item {
            if current.sections.is_empty() {
                current.sections.push(ChangelogSection {
                    kind: ChangeKind::Other,
                    title: SharedString::default(),
                    items: Vec::new(),
                });
            }
            if let Some(section) = current.sections.last_mut() {
                section.items.push(ChangelogItem::parse(text));
            }
        }
    }
    for release in &mut releases {
        release.sections.retain(|s| !s.items.is_empty());
    }
    releases
}

/// 把 `**标题**：正文` 拆成标题和正文
fn split_changelog_bullet(text: &str) -> (Option<&str>, &str) {
    if let Some(rest) = text.strip_prefix("**")
        && let Some((lead, tail)) = rest.split_once("**")
        && !lead.trim().is_empty()
    {
        return (Some(lead.trim()), tail.trim_start_matches(['：', ':', ' ']));
    }
    (None, text)
}

/// 开头是一段行内代码时返回代码和后面的文字。代码里有反引号时外面会多包几个（```` ``` ````），
/// 所以要找同样长度的结尾，再去掉两边各一个空格
fn leading_code(input: &str) -> Option<(&str, &str)> {
    let ticks = |s: &str| s.len() - s.trim_start_matches('`').len();
    let fence = ticks(input);
    if fence == 0 {
        return None;
    }
    let inner = &input[fence..];
    let mut from = 0;
    while let Some(found) = inner[from..].find('`') {
        let start = from + found;
        let end = start + ticks(&inner[start..]);
        if end - start == fence {
            let code = &inner[..start];
            let trimmed = code.strip_prefix(' ').and_then(|c| c.strip_suffix(' ')).filter(|c| !c.trim().is_empty());
            return Some((trimmed.unwrap_or(code), &inner[end..]));
        }
        from = end;
    }
    None
}

/// 解析行内的 `` `code` `` 和 `**bold**`；没有配对的符号原样保留
fn parse_changelog_inline(input: &str) -> ChangelogText {
    let mut out = String::with_capacity(input.len());
    let mut spans = Vec::new();
    let mut rest = input;
    while let Some(ch) = rest.chars().next() {
        let bold = || rest.strip_prefix("**")?.split_once("**").filter(|(inner, _)| !inner.is_empty());
        let marked = leading_code(rest)
            .map(|found| (found, InlineSpanKind::Code))
            .or_else(|| bold().map(|found| (found, InlineSpanKind::Bold)));
        if let Some(((inner, tail), kind)) = marked {
            let start = out.len();
            out.push_str(inner);
            spans.push((start..out.len(), kind));
            rest = tail;
        } else {
            // 没配上的一串反引号整串跳过，免得从中间再配一次
            let run = rest.len() - rest.trim_start_matches('`').len();
            let (plain, tail) = rest.split_at(run.max(ch.len_utf8()));
            out.push_str(plain);
            rest = tail;
        }
    }
    ChangelogText { text: out.into(), spans }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn embedded() -> [Vec<ChangelogRelease>; 2] {
        [EMBEDDED_CHANGELOG_EN, EMBEDDED_CHANGELOG_ZH].map(parse_changelog_releases)
    }

    #[test]
    fn changelog_parser_reads_embedded_and_multi_version_history() {
        let [embedded_en, embedded_zh] = embedded();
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
        assert_eq!(parsed[1].item_count(), 1);
        assert_eq!(parsed[1].sections[0].items[0].body.text.as_ref(), "修复问题 A");
    }

    #[test]
    fn every_embedded_entry_survives_parsing() {
        for (source, releases) in [EMBEDDED_CHANGELOG_EN, EMBEDDED_CHANGELOG_ZH].iter().zip(embedded()) {
            // 第一个正式版本之前的说明和未发布内容不算
            let released = &source[source.find(&format!("## [{}]", releases[0].version)).unwrap()..];
            let bullets = released.lines().filter(|l| l.starts_with("- ")).count();
            assert_eq!(releases.iter().map(ChangelogRelease::item_count).sum::<usize>(), bullets);
            for release in &releases {
                assert!(release.date.is_some(), "{}", release.version);
                for section in &release.sections {
                    assert_ne!(section.kind, ChangeKind::Other, "{} {}", release.version, section.title);
                    for item in &section.items {
                        let texts = item.title.iter().chain([&item.body]);
                        for text in texts {
                            assert!(!text.text.contains("**"), "{}: {}", release.version, text.text);
                            for (range, _) in &text.spans {
                                assert!(text.text.get(range.clone()).is_some());
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn categories_cover_both_languages_and_keep_unknown_ones() {
        for (title, kind) in [
            ("Added", ChangeKind::Added),
            ("新增功能", ChangeKind::Added),
            ("Improved", ChangeKind::Improved),
            ("Improved & Performance", ChangeKind::Improved),
            ("体验与性能优化", ChangeKind::Improved),
            ("Fixed", ChangeKind::Fixed),
            ("问题修复", ChangeKind::Fixed),
            ("Security", ChangeKind::Other),
        ] {
            assert_eq!(ChangeKind::from_title(title), kind, "{title}");
        }
        let parsed = parse_changelog_releases("## 1.0.0\n- loose\n### Security\n- a\n### Removed\n");
        let sections = &parsed[0].sections;
        assert_eq!(sections.len(), 2, "没有条目的分类不显示");
        assert_eq!((sections[0].title.as_ref(), sections[0].items.len()), ("", 1));
        assert_eq!(sections[1].title.as_ref(), "Security");
        assert_eq!(parsed[0].date, None);
    }

    #[test]
    fn an_item_may_have_only_a_title_or_only_a_body() {
        let parsed = parse_changelog_releases("## [2.0.0]\n### Added\n- **One (`F5`)**: body\n- **Two**\n- plain\n");
        let items = &parsed[0].sections[0].items;
        let title = |ix: usize| items[ix].title.as_ref().map(|t| t.text.as_ref());
        assert_eq!((title(0), items[0].body.text.as_ref()), (Some("One (F5)"), "body"));
        assert_eq!((title(1), items[1].body.text.as_ref()), (Some("Two"), ""));
        assert_eq!((title(2), items[2].body.text.as_ref()), (None, "plain"));
    }

    #[test]
    fn changelog_inline_parser_handles_code_bold_and_utf8() {
        let ChangelogText { text, spans } = parse_changelog_inline("支持 `<font>` 与 **中文高亮** 🎉 完整渲染");
        assert_eq!(text.as_ref(), "支持 <font> 与 中文高亮 🎉 完整渲染");
        assert_eq!(spans.len(), 2);
        assert_eq!(&text[spans[0].0.clone()], "<font>");
        assert_eq!(spans[0].1, InlineSpanKind::Code);
        assert_eq!(&text[spans[1].0.clone()], "中文高亮");
        assert_eq!(spans[1].1, InlineSpanKind::Bold);

        let fenced = parse_changelog_inline("输入 ```` ```lang ```` 后回车，或 ```` ``` ````");
        assert_eq!(fenced.text.as_ref(), "输入 ```lang 后回车，或 ```");
        assert_eq!(fenced.spans.len(), 2);

        let unpaired = parse_changelog_inline("5 ` 与 ** 和 ``");
        assert_eq!(unpaired.text.as_ref(), "5 ` 与 ** 和 ``");
        assert!(unpaired.spans.is_empty());
    }
}
