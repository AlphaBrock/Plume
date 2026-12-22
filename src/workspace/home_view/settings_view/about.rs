//! 设置页「关于」：版本信息、检查更新与热更新。版本说明页见 `release_notes.rs`。

use gpui_kit::{
    AnyElement, BoxShadow, Context, FontWeight, ImageSource, IntoElement, ParentElement, Styled,
    Window, div, img, px,
};
use gpui_kit::component::button::ButtonVariants;
use gpui_kit::component::{Disableable, WindowExt, h_flex, v_flex};
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;

use crate::{platform, storage};
use crate::ui::i18n::Locale;
use crate::ui::theme::Palette;
use crate::workspace::home_view::settings_view::{app_logo_image, settings_row, standalone_card};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{UpdateCheckState, action_button, lucide_icon};
use crate::platform::updater::{ReleaseCheckOutcome, ReleaseUpdateInfo, check_github_release_update};
#[cfg(test)]
use crate::platform::updater::parse_github_release;

use super::changelog::parsed_changelog;

const PROJECT_HOMEPAGE_URL: &str = "https://github.com/AlphaBrock/Plume";
const PROJECT_HOMEPAGE_LABEL: &str = "github.com/AlphaBrock/Plume";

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

    /// 版本更新检查与方案 A 一键热更新的卡片（已对接 GitHub Releases API）。「关于」页一直显示，版本说明页只在有新版本时显示。
    pub(super) fn render_update_card(
        &self,
        pal: Palette,
        locale: Locale,
        card_shadow: &[BoxShadow],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let version = env!("CARGO_PKG_VERSION");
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
            // 和 `settings_row` 一样的排版，但有新版本时按钮有三个，窄窗口里放不下就换到下一行
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_x(px(18.))
                    .gap_y(px(10.))
                    .px(px(20.))
                    .py(px(15.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(150.))
                            .text_size(px(14.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(pal.text)
                            .child(update_title),
                    )
                    .child(div().flex_shrink_0().child(update_control)),
            )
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

        standalone_card(update_inner, pal, card_shadow)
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

        // 卡片 1：版本更新检查与热更新
        let update_card = self.render_update_card(pal, locale, card_shadow, cx);

        // 卡片 2：当前版本说明（点击平滑进入设置内嵌版本详情页，内容直接同步自 CHANGELOG）
        let release_summary_desc = parsed_changelog(locale).first().map(|rel| {
            let count_label =
                locale.format("settings_release_notes_items_count", "count", &rel.item_count());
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
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.home.open_release_notes();
                        // 「查看」按钮马上就没了，把焦点收回来，方向键才能直接用
                        window.focus(&this.focus_handle, cx);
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
}
