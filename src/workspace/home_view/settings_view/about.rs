//! 设置页「关于」：版本信息、检查更新与热更新、内置更新日志的解析与展示。

use std::ops::Range;
use std::sync::OnceLock;

use gpui_kit::{
    AnyElement, BoxShadow, Context, Div, FontWeight, HighlightStyle, Hsla, ImageSource,
    InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, StyledText,
    Window, div, img, px, rgb, rgba, transparent_black,
};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{Disableable, Icon, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::separator::Separator;
use gpui_kit::component::tag::Tag;
use gpui_kit::prelude::*;

use crate::{platform, storage};
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::ui::theme;
use crate::workspace::home_view::settings_view::{
    app_logo_image, section_icon_path, settings_row, standalone_card,
};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{UpdateCheckState, action_button, lucide_icon};
use crate::platform::updater::{ReleaseCheckOutcome, ReleaseUpdateInfo, check_github_release_update};
#[cfg(test)]
use crate::platform::updater::parse_github_release;

const PROJECT_HOMEPAGE_URL: &str = "https://github.com/AlphaBrock/Plume";
const PROJECT_RELEASES_URL: &str = "https://github.com/AlphaBrock/Plume/releases";
const PROJECT_HOMEPAGE_LABEL: &str = "github.com/AlphaBrock/Plume";
const EMBEDDED_CHANGELOG_EN: &str = include_str!("../../../../CHANGELOG.md");
const EMBEDDED_CHANGELOG_ZH: &str = include_str!("../../../../CHANGELOG.zh-CN.md");

fn parsed_changelog(locale: crate::ui::i18n::Locale) -> &'static [ChangelogRelease] {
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
struct ChangelogSection {
    title: String,
    items: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChangelogRelease {
    version: String,
    date: Option<String>,
    sections: Vec<ChangelogSection>,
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
fn split_changelog_bullet(text: &str) -> (Option<String>, String) {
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

fn render_changelog_styled_text(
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

fn update_state_from_outcome(outcome: ReleaseCheckOutcome) -> UpdateCheckState {
    match outcome {
        ReleaseCheckOutcome::UpToDate => UpdateCheckState::UpToDate,
        ReleaseCheckOutcome::Available(info) => UpdateCheckState::Available(info),
        ReleaseCheckOutcome::Failed(err) => UpdateCheckState::Failed(err),
    }
}

#[cfg(test)]
fn parse_github_release_update(
    status: u16,
    body: &[u8],
    current_version: &str,
) -> UpdateCheckState {
    update_state_from_outcome(parse_github_release(status, body, current_version))
}

impl MarkdownWorkspace {
    pub(super) fn check_for_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.home.update_check,
            UpdateCheckState::Checking
                | UpdateCheckState::Downloading { .. }
                | UpdateCheckState::Installing { .. }
        ) {
            return;
        }
        self.home.update_check = UpdateCheckState::Checking;
        cx.notify();

        let current_version = env!("CARGO_PKG_VERSION").to_string();
        cx.spawn_in(window, async move |weak, cx| {
            let result = cx
                .background_spawn(async move {
                    #[cfg(windows)]
                    {
                        update_state_from_outcome(check_github_release_update(
                            &current_version,
                            |url, headers| {
                                platform::fetch_url_bytes_with_headers(url, "GET", headers)
                                    .map(|(status, _, body)| (status, body))
                                    .map_err(|err| err.to_string())
                            },
                        ))
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = current_version;
                        UpdateCheckState::UpToDate
                    }
                })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if let UpdateCheckState::Failed(ref err) = result {
                    let msg = Self::locale(cx).format("error_notice", "error", err);
                    window.push_notification(Notification::error(msg), cx);
                }
                this.home.update_check = result;
                cx.notify();
            });
        })
        .detach();
    }

    /// 方案 A 一键无感热更新：后台下载 + SHA-256 校验 + NTFS 原子换壳 + 全工作区热交接快照 + 命名管道握手切换。
    pub(super) fn start_hot_update(
        &mut self,
        info: ReleaseUpdateInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.home.update_check,
            UpdateCheckState::Downloading { .. } | UpdateCheckState::Installing { .. }
        ) {
            return;
        }
        let Some(exe_url) = info
            .exe_asset_url
            .clone()
            .filter(|u| platform::updater::is_trusted_release_asset_url(u))
        else {
            let safe_url = if platform::updater::is_trusted_release_page_url(&info.html_url) {
                info.html_url.as_str()
            } else {
                platform::updater::GITHUB_RELEASES_PAGE_URL
            };
            cx.open_url(safe_url);
            return;
        };
        let version = info.version.clone();
        let expected_size = info.expected_size;
        let sha256_url = info.sha256_asset_url.clone();
        let exe_name = info.exe_asset_name.clone();

        self.home.update_check = UpdateCheckState::Downloading {
            version: version.clone(),
            downloaded: 0,
            total: expected_size,
        };
        cx.notify();

        let (prog_tx, mut prog_rx) = futures::channel::mpsc::unbounded::<(u64, Option<u64>)>();
        let version_prog = version.clone();
        cx.spawn_in(window, async move |weak, cx| {
            use futures::StreamExt as _;
            while let Some((downloaded, total)) = prog_rx.next().await {
                let mut latest = (downloaded, total);
                while let Ok(next) = prog_rx.try_recv() {
                    latest = next;
                }
                let ok = weak
                    .update(cx, |this, cx| {
                        if matches!(this.home.update_check, UpdateCheckState::Downloading { .. }) {
                            this.home.update_check = UpdateCheckState::Downloading {
                                version: version_prog.clone(),
                                downloaded: latest.0,
                                total: latest.1.or(expected_size),
                            };
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !ok {
                    break;
                }
            }
        })
        .detach();

        cx.spawn_in(window, async move |weak, cx| {
            // 1. 后台线程下载新二进制与可选 SHA-256 摘要并执行完整性校验
            let download_res: Result<Vec<u8>, String> = cx
                .background_spawn(async move {
                    #[cfg(windows)]
                    {
                        const MAX_EXE_BYTES: usize = 128 * 1024 * 1024;
                        let mut last_sent = 0u64;
                        let (status, bytes) = platform::download_url_bytes_with_progress(
                            &exe_url,
                            MAX_EXE_BYTES,
                            |done, total| {
                                if done == 0
                                    || done.saturating_sub(last_sent) >= 128 * 1024
                                    || total.is_some_and(|t| done >= t)
                                {
                                    last_sent = done;
                                    let _ = prog_tx.unbounded_send((done, total));
                                }
                            },
                        )
                        .map_err(|e| e.to_string())?;
                        if !(200..300).contains(&status) {
                            return Err(format!("HTTP {status}"));
                        }
                        // 强制 fail-closed SHA-256 校验：缺失校验资产或拉取/解析失败均中止安装，绝不跳过校验执行未知二进制
                        let Some(sha_url) = sha256_url
                            .as_deref()
                            .filter(|u| platform::updater::is_trusted_release_asset_url(u))
                        else {
                            return Err("release is missing required SHA-256 checksum asset".into());
                        };
                        let (st, _, sha_bytes) = platform::fetch_url_bytes_with_headers(
                            sha_url,
                            "GET",
                            &[("Accept", "*/*")],
                        )
                        .map_err(|e| format!("failed to fetch SHA-256 checksum: {e}"))?;
                        if !(200..300).contains(&st) {
                            return Err(format!("failed to fetch SHA-256 checksum: HTTP {st}"));
                        }
                        let text = String::from_utf8_lossy(&sha_bytes);
                        let expected_sha = platform::updater::parse_sha256_text(
                            &text,
                            exe_name.as_deref(),
                        )
                        .ok_or_else(|| "SHA-256 checksum file does not contain matching entry".to_string())?;
                        // zip 资产在此解压出 Plume.exe；摘要校验针对下载到的原始文件
                        platform::updater::unpack_downloaded_update(
                            bytes,
                            exe_name.as_deref(),
                            Some(expected_sha.as_str()),
                        )
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = (exe_url, sha256_url, exe_name, prog_tx);
                        Err("hot update is only supported on Windows".into())
                    }
                })
                .await;

            let exe_bytes = match download_res {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = weak.update_in(cx, |this, window, cx| {
                        let msg = Self::locale(cx).format("error_notice", "error", &err);
                        window.push_notification(Notification::error(msg), cx);
                        this.home.update_check = UpdateCheckState::Failed(err);
                        cx.notify();
                    });
                    return;
                }
            };

            // 2. 切到 Installing 状态并在主线程捕获全工作区无损热交接快照（含所有未保存草稿）
            let snapshot = match weak.update_in(cx, |this, window, cx| {
                this.home.update_check = UpdateCheckState::Installing {
                    version: version.clone(),
                };
                cx.notify();
                storage::save_prefs(&this.prefs);
                this.capture_hot_handoff_snapshot(version.clone(), window, cx)
            }) {
                Ok(snap) => snap,
                Err(_) => return,
            };

            // 3. 后台线程执行：写入 staging 文件 → 写入快照 → NTFS 原子换壳 → 启动新进程 → 管道等待 READY
            let handoff_res: Result<(), String> = cx
                .background_spawn(async move {
                    let current_exe =
                        std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
                    let staged = platform::updater::staging_path_for(&current_exe);
                    if let Err(e) = std::fs::write(&staged, &exe_bytes) {
                        let _ = std::fs::remove_file(&staged);
                        return Err(format!("failed to write staged binary: {e}"));
                    }
                    // 新进程一起来就读设置，这边还没写完的先写完
                    storage::flush_prefs();
                    let snap_path = platform::updater::save_handoff_snapshot(&snapshot)?;
                    let token = platform::updater::generate_handoff_token();

                    // 先确保命名管道创建完毕，再执行换壳与拉起新进程，避免盲等 sleep 或管道未就绪
                    let listener = match platform::updater::HandoffListener::start(&token) {
                        Ok(l) => l,
                        Err(e) => {
                            let _ = std::fs::remove_file(&staged);
                            let _ = std::fs::remove_file(&snap_path);
                            return Err(e);
                        }
                    };

                    let mut guard = match platform::updater::SwapGuard::swap(&current_exe, &staged) {
                        Ok(g) => g,
                        Err(e) => {
                            listener.abort();
                            let _ = std::fs::remove_file(&staged);
                            let _ = std::fs::remove_file(&snap_path);
                            return Err(e);
                        }
                    };

                    let mut child = match platform::updater::spawn_hot_handoff_process(
                        &current_exe,
                        &snap_path,
                        &token,
                    ) {
                        Ok(c) => c,
                        Err(err) => {
                            listener.abort();
                            guard.rollback();
                            let _ = std::fs::remove_file(&snap_path);
                            return Err(err);
                        }
                    };

                    let ready = listener.wait(std::time::Duration::from_secs(12));
                    if ready {
                        guard.commit();
                        Ok(())
                    } else {
                        // 超时回滚前先结束卡住的新进程，避免可执行文件句柄占用阻止替换；
                        // 进程迟迟不退出也继续回滚，`rollback` 会把仍被占用的新 exe 改名挪走
                        platform::kill_with_grace(&mut child);
                        guard.rollback();
                        let _ = std::fs::remove_file(&snap_path);
                        Err("updated process did not acknowledge readiness; rolled back safely".into())
                    }
                })
                .await;

            match handoff_res {
                Ok(()) => {
                    let _ = weak.update(cx, |this, cx| {
                        this.hot_handoff_exiting = true;
                        cx.quit();
                    });
                }
                Err(err) => {
                    let _ = weak.update_in(cx, |this, window, cx| {
                        let msg = Self::locale(cx).format("error_notice", "error", &err);
                        window.push_notification(Notification::error(msg), cx);
                        this.home.update_check = UpdateCheckState::Failed(err);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    /// 与 Plume 设置中心视觉体系完全统一的版本更新说明详情页（直接解析内嵌 CHANGELOG.md / CHANGELOG.zh-CN.md）。
    pub(super) fn render_settings_release_notes(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> Div {
        let dark = theme::is_dark(cx);
        let current_ver = env!("CARGO_PKG_VERSION");
        let releases = parsed_changelog(locale);
        let sel = self
            .home.release_notes_selected
            .filter(|&ix| ix < releases.len());
        let current_badge = locale.text("settings_release_notes_current");

        // 顶部返回按钮与页面标题行（与设置各页 22px 标题节奏一致）
        let back_btn = h_flex()
            .id("rn-back-about")
            .h(px(28.))
            .px(px(8.))
            .ml(px(-8.))
            .gap(px(5.))
            .items_center()
            .rounded(px(7.))
            .cursor_pointer()
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(pal.text_muted)
            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
            .on_click(cx.listener(|this, _, _, cx| {
                this.home.close_release_notes();
                cx.notify();
            }))
            .child(
                Icon::default()
                    .path("icons/arrow-left.svg")
                    .size(px(13.5))
                    .flex_shrink_0(),
            )
            .child(locale.text("settings_release_notes_back_about"));

        let subtitle = locale.format("settings_release_notes_subtitle", "version", &current_ver);

        let header = v_flex()
            .w_full()
            .gap(px(8.))
            .child(h_flex().child(back_btn))
            .child(
                h_flex()
                    .w_full()
                    .items_end()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        v_flex()
                            .min_w_0()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(22.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(locale.text("settings_release_notes_dialog_title")),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(pal.text_muted)
                                    .child(subtitle),
                            ),
                    )
                    .child(
                        action_button("rn-open-github-releases")
                            .outline()
                            .icon(lucide_icon("icons/external-link.svg"))
                            .label(locale.text("settings_release_notes_github"))
                            .on_click(|_, _, cx| {
                                cx.open_url(PROJECT_RELEASES_URL);
                            }),
                    ),
            );

        // 版本筛选胶囊条（沿用 Plume 克制的中性卡片浮起态，无刺眼彩色边框）
        let mut version_strip = h_flex().w_full().flex_wrap().items_center().gap(px(6.));
        for (ix, rel) in releases.iter().enumerate() {
            let active = sel == Some(ix);
            let is_current = rel.version == current_ver;
            let shadow = card_shadow.to_vec();
            version_strip = version_strip.child(
                h_flex()
                    .id(("rn-ver-pill", ix))
                    .h(px(32.))
                    .px(px(12.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .cursor_pointer()
                    .text_size(px(13.))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if active { pal.text } else { pal.text_muted })
                    .when(active, |d| {
                        d.bg(pal.card_surface)
                            .border_color(pal.border)
                            .shadow(shadow)
                    })
                    .when(!active, |d| {
                        d.border_color(transparent_black())
                            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.home.release_notes_selected != Some(ix) {
                            this.home.release_notes_selected = Some(ix);
                            cx.notify();
                        }
                    }))
                    .when(is_current, |d| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .size(px(6.))
                                .rounded_full()
                                .bg(pal.accent),
                        )
                    })
                    .child(format!("v{}", rel.version)),
            );
        }

        if releases.len() > 1 {
            let is_all = sel.is_none();
            let shadow = card_shadow.to_vec();
            version_strip = version_strip.child(
                h_flex()
                    .id("rn-ver-pill-all")
                    .h(px(32.))
                    .px(px(12.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .cursor_pointer()
                    .text_size(px(13.))
                    .font_weight(if is_all {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_all { pal.text } else { pal.text_muted })
                    .when(is_all, |d| {
                        d.bg(pal.card_surface)
                            .border_color(pal.border)
                            .shadow(shadow)
                    })
                    .when(!is_all, |d| {
                        d.border_color(transparent_black())
                            .hover(move |s| s.bg(pal.hover_bg).text_color(pal.text))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.home.release_notes_selected.is_some() {
                            this.home.release_notes_selected = None;
                            cx.notify();
                        }
                    }))
                    .child(locale.text("settings_release_notes_all"))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(pal.text_dimmed)
                            .child(releases.len().to_string()),
                    ),
            );
        }

        // 版本详情列表（严格对齐设置页 settings_group / settings_row 卡片体系）
        let visible_releases: Vec<&ChangelogRelease> = match sel {
            Some(ix) => releases.get(ix).into_iter().collect(),
            None => releases.iter().collect(),
        };

        let mut content_col = v_flex().w_full().gap(px(26.));
        for (r_ix, rel) in visible_releases.into_iter().enumerate() {
            let is_current = rel.version == current_ver;
            let total_items: usize = rel.sections.iter().map(|s| s.items.len()).sum();
            let count_text =
                locale.format("settings_release_notes_items_count", "count", &total_items);
            let meta_right = match &rel.date {
                Some(date) => format!("{date}  ·  {count_text}"),
                None => count_text,
            };

            let mut rel_col = v_flex().w_full().gap(px(16.)).when(r_ix > 0, |d| {
                d.pt(px(22.)).border_t_1().border_color(pal.subtle_border)
            });

            // 版本标题头（简洁单行，左版本号 + 轻徽标，右发布日期与更新条目数）
            rel_col = rel_col.child(
                h_flex()
                    .w_full()
                    .px(px(4.))
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(16.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(pal.text)
                                    .child(format!("Plume v{}", rel.version)),
                            )
                            .when(is_current, |d| {
                                d.child(
                                    Tag::custom(
                                        pal.accent.opacity(0.11),
                                        pal.accent,
                                        transparent_black(),
                                    )
                                    .xsmall()
                                    .rounded_full()
                                    .px(px(7.))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(current_badge),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(pal.text_dimmed)
                            .child(meta_right),
                    ),
            );

            for sec in &rel.sections {
                let mut card = v_flex()
                    .w_full()
                    .rounded(px(12.))
                    .bg(pal.card_surface)
                    .border_1()
                    .border_color(pal.border)
                    .shadow(card_shadow.to_vec())
                    .overflow_hidden();

                for (item_ix, item) in sec.items.iter().enumerate() {
                    if item_ix > 0 {
                        card = card.child(Separator::horizontal());
                    }
                    let (lead, body_text) = split_changelog_bullet(item);
                    let row_el: AnyElement = match lead {
                        Some(prefix) if !body_text.is_empty() => v_flex()
                            .w_full()
                            .px(px(20.))
                            .py(px(14.))
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .line_height(px(20.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text)
                                    .child(render_changelog_styled_text(
                                        &prefix, pal, dark, true,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .line_height(px(19.5))
                                    .text_color(pal.text_muted)
                                    .child(render_changelog_styled_text(
                                        &body_text, pal, dark, false,
                                    )),
                            )
                            .into_any_element(),
                        Some(prefix) => div()
                            .w_full()
                            .px(px(20.))
                            .py(px(13.))
                            .text_size(px(13.5))
                            .line_height(px(20.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text)
                            .child(render_changelog_styled_text(&prefix, pal, dark, true))
                            .into_any_element(),
                        None => h_flex()
                            .w_full()
                            .items_start()
                            .gap(px(10.))
                            .px(px(20.))
                            .py(px(13.))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .mt(px(8.))
                                    .size(px(4.5))
                                    .rounded_full()
                                    .bg(pal.text_dimmed.opacity(0.65)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(13.))
                                    .line_height(px(20.5))
                                    .text_color(pal.text_muted)
                                    .child(render_changelog_styled_text(
                                        &body_text, pal, dark, false,
                                    )),
                            )
                            .into_any_element(),
                    };
                    card = card.child(row_el);
                }

                let mut group = v_flex().w_full().gap(px(8.));
                if !sec.title.is_empty() {
                    group = group.child(
                        h_flex()
                            .w_full()
                            .px(px(4.))
                            .items_center()
                            .justify_between()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        Icon::default()
                                            .path(section_icon_path(&sec.title))
                                            .size(px(13.))
                                            .flex_shrink_0()
                                            .text_color(pal.text_dimmed),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(pal.text_muted)
                                            .child(sec.title.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(pal.text_dimmed)
                                    .child(sec.items.len().to_string()),
                            ),
                    );
                }
                group = group.child(card);
                rel_col = rel_col.child(group);
            }

            content_col = content_col.child(rel_col);
        }

        v_flex()
            .w_full()
            .items_center()
            .px(px(36.))
            .py(px(32.))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(680.))
                    .gap(px(20.))
                    .child(header)
                    .child(version_strip)
                    .child(content_col),
            )
    }

    pub(super) fn render_settings_about(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let version = env!("CARGO_PKG_VERSION");
        let logo_el = if let Some(render_img) = app_logo_image() {
            div()
                .size(px(72.))
                .rounded(px(16.))
                .overflow_hidden()
                .shadow(card_shadow.to_vec())
                .child(img(ImageSource::Render(render_img)).size(px(72.)))
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(72.))
                .rounded(px(16.))
                .bg(pal.accent)
                .shadow(card_shadow.to_vec())
                .child(
                    lucide_icon("icons/feather.svg")
                        .size(px(36.))
                        .text_color(gpui_kit::white()),
                )
                .into_any_element()
        };

        // 无背景卡片的极简居中 Hero（直接呈现在画布上）
        let hero = v_flex()
            .w_full()
            .items_center()
            .pt(px(8.))
            .pb(px(14.))
            .gap(px(8.))
            .child(logo_el)
            .child(
                div()
                    .pt(px(4.))
                    .text_size(px(21.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(pal.text)
                    .child("Plume"),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(pal.text_muted)
                    .child(locale.format("settings_about_version", "version", &version)),
            )
            .child(
                div()
                    .text_center()
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .text_color(pal.text_muted)
                    .child(locale.text("settings_about_tagline")),
            );

        // 卡片 1：版本更新检查与方案 A 一键热更新（已对接 GitHub Releases API）
        let mut progress_ratio: Option<f32> = None;
        let (update_title, update_control) = match &self.home.update_check {
            UpdateCheckState::Idle => (
                locale.format("settings_update_idle", "version", &version),
                action_button("set-check-update")
                    .outline()
                    .label(locale.text("settings_check_update"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.check_for_updates(window, cx);
                    }))
                    .into_any_element(),
            ),
            UpdateCheckState::Checking => (
                locale.text("settings_update_checking").to_string(),
                action_button("set-check-update")
                    .outline()
                    .disabled(true)
                    .label(locale.text("settings_check_update"))
                    .into_any_element(),
            ),
            UpdateCheckState::UpToDate => (
                locale.text("settings_update_up_to_date").to_string(),
                action_button("set-check-update")
                    .outline()
                    .label(locale.text("settings_check_update"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.check_for_updates(window, cx);
                    }))
                    .into_any_element(),
            ),
            UpdateCheckState::Available(info) => {
                let info_for_hot = info.clone();
                let html_url = info.html_url.clone();
                let supports_hot = info.exe_asset_url.is_some();
                (
                    locale.format("settings_update_available", "version", &info.version),
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(if supports_hot {
                            action_button("set-hot-update")
                                .primary()
                                .label(locale.text("settings_hot_update"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_hot_update(info_for_hot.clone(), window, cx);
                                }))
                        } else {
                            let dl_url = html_url.clone();
                            action_button("set-download-update")
                                .primary()
                                .label(locale.text("settings_download_update"))
                                .on_click(move |_, _, cx| {
                                    cx.open_url(&dl_url);
                                })
                        })
                        .when(supports_hot, |row| {
                            let page_url = html_url.clone();
                            row.child(
                                action_button("set-release-page")
                                    .outline()
                                    .label(locale.text("settings_release_page"))
                                    .on_click(move |_, _, cx| {
                                        cx.open_url(&page_url);
                                    }),
                            )
                        })
                        .child(
                            action_button("set-check-update")
                                .outline()
                                .label(locale.text("settings_check_update"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.check_for_updates(window, cx);
                                })),
                        )
                        .into_any_element(),
                )
            }
            UpdateCheckState::Downloading {
                version: next_ver,
                downloaded,
                total,
            } => {
                let title = if let Some(t) = total.filter(|&n| n > 0) {
                    let ratio = (*downloaded as f32 / t as f32).clamp(0.0, 1.0);
                    progress_ratio = Some(ratio);
                    let pct = (ratio * 100.0).round() as u32;
                    locale
                        .format("settings_update_downloading", "version", next_ver)
                        .replace("{pct}", &pct.to_string())
                } else {
                    let mb = format!("{:.1}", *downloaded as f64 / (1024.0 * 1024.0));
                    locale
                        .format("settings_update_downloading_bytes", "version", next_ver)
                        .replace("{mb}", &mb)
                };
                (
                    title,
                    action_button("set-hot-update-busy")
                        .outline()
                        .disabled(true)
                        .label(locale.text("settings_hot_update"))
                        .into_any_element(),
                )
            }
            UpdateCheckState::Installing { version: next_ver } => {
                progress_ratio = Some(1.0);
                (
                    locale.format("settings_update_installing", "version", next_ver),
                    action_button("set-hot-update-install")
                        .outline()
                        .disabled(true)
                        .label(locale.text("settings_hot_update"))
                        .into_any_element(),
                )
            }
            UpdateCheckState::Failed(_) => (
                locale.text("settings_update_failed").to_string(),
                action_button("set-check-update")
                    .outline()
                    .label(locale.text("settings_check_update"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.check_for_updates(window, cx);
                    }))
                    .into_any_element(),
            ),
        };

        let update_inner = v_flex()
            .w_full()
            .child(settings_row(update_title, None, update_control, pal))
            .when_some(progress_ratio, |d, ratio| {
                d.child(
                    div()
                        .w_full()
                        .px(px(20.))
                        .pb(px(14.))
                        .child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded_full()
                                .bg(pal.subtle_border)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative(ratio))
                                        .rounded_full()
                                        .bg(pal.accent),
                                ),
                        ),
                )
            })
            .into_any_element();

        let update_card = standalone_card(update_inner, pal, card_shadow);

        // 卡片 2：当前版本说明（点击平滑进入设置内嵌版本详情页，内容直接同步自 CHANGELOG）
        let release_summary_desc = parsed_changelog(locale).first().map(|rel| {
            let count: usize = rel.sections.iter().map(|s| s.items.len()).sum();
            let count_label =
                locale.format("settings_release_notes_items_count", "count", &count);
            match &rel.date {
                Some(date) => format!("v{} · {date} · {count_label}", rel.version),
                None => format!("v{} · {count_label}", rel.version),
            }
        });
        let release_notes_card = standalone_card(
            settings_row(
                locale.text("settings_release_notes_title").to_string(),
                release_summary_desc,
                action_button("set-release-notes")
                    .outline()
                    .label(locale.text("settings_view_release_notes"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.home.open_release_notes();
                        cx.notify();
                    }))
                    .into_any_element(),
                pal,
            ),
            pal,
            card_shadow,
        );

        // 卡片 3：项目主页
        let homepage_card = standalone_card(
            settings_row(
                locale.text("settings_homepage_title").to_string(),
                Some(PROJECT_HOMEPAGE_LABEL.to_string()),
                action_button("set-open-homepage")
                    .outline()
                    .label(locale.text("settings_open_homepage"))
                    .on_click(|_, _, cx| {
                        cx.open_url(PROJECT_HOMEPAGE_URL);
                    })
                    .into_any_element(),
                pal,
            ),
            pal,
            card_shadow,
        );

        v_flex()
            .w_full()
            .gap(px(14.))
            .child(hero)
            .child(update_card)
            .child(release_notes_card)
            .child(homepage_card)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;
    use crate::platform::updater::compare_semver;

    #[test]
    fn semver_comparison_handles_v_prefix_and_numeric_order() {
        assert_eq!(compare_semver("v0.3.2", "0.3.1"), Some(Ordering::Greater));
        assert_eq!(compare_semver("0.3.1", "v0.3.1"), Some(Ordering::Equal));
        assert_eq!(compare_semver("0.10.0", "0.3.1"), Some(Ordering::Greater));
        assert_eq!(compare_semver("0.3.0", "0.3.1"), Some(Ordering::Less));
        assert_eq!(compare_semver("1.0.0-rc.1", "0.9.9"), Some(Ordering::Greater));
    }

    #[test]
    fn github_release_parser_detects_newer_or_up_to_date_and_handles_404() {
        assert_eq!(
            parse_github_release_update(404, b"{}", "0.3.1"),
            UpdateCheckState::UpToDate
        );
        let newer = br#"{"tag_name":"v0.4.0","html_url":"https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0"}"#;
        assert_eq!(
            parse_github_release_update(200, newer, "0.3.1"),
            UpdateCheckState::Available(ReleaseUpdateInfo {
                version: "0.4.0".into(),
                html_url: "https://github.com/AlphaBrock/Plume/releases/tag/v0.4.0".into(),
                exe_asset_url: None,
                exe_asset_name: None,
                sha256_asset_url: None,
                expected_size: None,
            })
        );
        let same = br#"{"tag_name":"v0.3.1","html_url":"https://github.com/AlphaBrock/Plume/releases/tag/v0.3.1"}"#;
        assert_eq!(
            parse_github_release_update(200, same, "0.3.1"),
            UpdateCheckState::UpToDate
        );
    }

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
