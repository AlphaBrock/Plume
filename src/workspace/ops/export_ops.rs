//! 导出 HTML、PDF 和 Word：选位置、后台生成、进度与完成提示；复制到微信公众号。

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;

use gpui_kit::{App, Context, FontWeight, IntoElement, ParentElement, Styled, Window, div, rems};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme, Icon, IconName, WindowExt, h_flex};
use gpui_kit::prelude::*;

use crate::export::html as export;
use crate::export::scope::ExportScope;
use crate::export::wechat;
use crate::{Shell, platform};
use crate::storage::{self, fileio};
use crate::ui::overwrite::may_write_to;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{action_button, lucide_icon, with_export_extension};

struct PdfExportProgressNotice;
struct DocxExportProgressNotice;
struct WechatCopyNotice;

/// 有图片没放进导出文件时说一声，不让用户发出去才发现缺图
fn notify_skipped_images(count: usize, window: &mut Window, cx: &mut App) {
    if count > 0 {
        let msg = MarkdownWorkspace::locale(cx).format("export_images_skipped", "count", &count);
        window.push_notification(Notification::warning(msg).autohide(false), cx);
    }
}

/// 导出 HTML / PDF 成功后弹出可点击的 `gpui-kit` 原生 `Notification`：
/// 点击操作按钮或提示卡片均可在资源管理器中定位导出的文件并自动关闭提示。
fn push_exported_notification(path: PathBuf, window: &mut Window, cx: &mut App) {
    let locale = MarkdownWorkspace::locale(cx);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let title = locale.format("exported_notice", "name", &file_name);
    let action_label = locale.text("exported_reveal_action");
    let btn_id: gpui_kit::SharedString = format!("export-reveal-{}", path.display()).into();
    let btn_path = path.clone();
    let card_path = path;

    window.push_notification(
        Notification::new()
            .items_center()
            // 组件自带的图标固定在顶部，只有一行字时会比文字和按钮高；自己把图标和文字放在一行里
            .content(move |_, _, cx| {
                h_flex()
                    .items_start()
                    .gap_3()
                    .text_sm()
                    .line_height(rems(1.25))
                    .child(
                        h_flex()
                            .flex_none()
                            .h(rems(1.25))
                            .child(Icon::new(IconName::CircleCheck).text_color(cx.theme().success)),
                    )
                    .child(div().flex_1().min_w_0().font_weight(FontWeight::SEMIBOLD).child(title.clone()))
                    .into_any_element()
            })
            .cursor_pointer()
            .action(move |_, _, cx| {
                let p = btn_path.clone();
                action_button(btn_id.clone())
                    .outline()
                    .icon(lucide_icon("icons/folder-open.svg"))
                    .label(action_label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        platform::reveal_in_explorer(&p);
                        this.dismiss(window, cx);
                    }))
            })
            .on_click(move |_, _, _| {
                platform::reveal_in_explorer(&card_path);
            }),
        cx,
    );
}

/// 要导出的文档
struct ExportSource {
    text: String,
    path: Option<PathBuf>,
    root: Option<PathBuf>,
}

impl ExportSource {
    /// 导出用的 Markdown，双链已经换成普通链接。要扫描工作区，在后台线程调用
    fn read(self) -> String {
        crate::links::for_export(self.text, self.path.as_deref(), self.root.as_deref())
    }
}

impl MarkdownWorkspace {
    fn export_source(&self, cx: &App) -> ExportSource {
        ExportSource { text: self.current_markdown(cx), path: self.doc.file_path.clone(), root: self.folder_root.clone() }
    }

    /// 除了文档目录，导出时还能从哪里取图：打开的工作区、设置里自定义的图片目录
    fn export_image_dirs(&self) -> Vec<PathBuf> {
        let custom = crate::media::picgo::resolve_copy_target_dir(
            storage::ImageInsertAction::CopyToCustomPath,
            &self.prefs.image_custom_path,
            self.doc.file_path.as_deref(),
        );
        self.folder_root.iter().cloned().chain(custom).collect()
    }

    pub(in crate::workspace) fn export_html(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let title = self.document_title(locale);
        let default_name = format!(
            "{}.html",
            title.trim_end_matches(".md").trim_end_matches(".markdown")
        );
        let base_dir = self.asset_base_dir().filter(|p| p.is_dir());
        let start_dir = base_dir.clone().unwrap_or_default();
        let image_dirs = self.export_image_dirs();
        let md = self.export_source(cx);
        let dark = cx.global::<Shell>().dark;

        let dialog = cx.prompt_for_new_path(&start_dir, Some(&default_name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = dialog.await else {
                return;
            };
            let path = with_export_extension(raw_path.clone(), "html");
            if !may_write_to(&path, &raw_path, cx).await {
                return;
            }
            let write_res = cx
                .background_spawn({
                    let path = path.clone();
                    async move {
                        let skipped = RefCell::<BTreeSet<PathBuf>>::default();
                        let scope = ExportScope {
                            base_dir: base_dir.as_deref(),
                            extra_roots: &image_dirs,
                            locale,
                            skipped: Some(&skipped),
                        };
                        let html = export::render_standalone_html(&title, &md.read(), dark, &scope);
                        fileio::write_atomic(&path, html.as_bytes()).map(|()| skipped.into_inner().len())
                    }
                })
                .await;
            let _ = this.update_in(cx, |_this, window, cx| {
                let locale = Self::locale(cx);
                match write_res {
                    Ok(skipped) => {
                        push_exported_notification(path, window, cx);
                        notify_skipped_images(skipped, window, cx);
                    }
                    Err(error) => {
                        let msg = locale.format("error_notice", "error", &error);
                        window.push_notification(Notification::error(msg), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 整篇文档转成公众号能用的富文本放进剪贴板，始终是浅色样式，不受选区影响。
    pub(in crate::workspace) fn copy_for_wechat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let base_dir = self.asset_base_dir().filter(|p| p.is_dir());
        let image_dirs = self.export_image_dirs();
        let md = self.export_source(cx);

        let task = cx.background_spawn(async move {
            let scope = ExportScope {
                base_dir: base_dir.as_deref(),
                extra_roots: &image_dirs,
                locale,
                skipped: None,
            };
            let article = wechat::render(&md.read(), &scope);
            platform::clipboard_html::write_clipboard_html(&article.html, &article.text).map(|()| article.missing)
        });
        cx.spawn_in(window, async move |this, cx| {
            // 图多或要下载图片时才需要等，等得久了给个提示
            let mut task = std::pin::pin!(task);
            let slow = cx.background_executor().timer(std::time::Duration::from_millis(400));
            let result = match futures::future::select(task.as_mut(), std::pin::pin!(slow)).await {
                futures::future::Either::Left((result, _)) => result,
                futures::future::Either::Right(_) => {
                    let _ = this.update_in(cx, |_this, window, cx| {
                        let notice = Notification::info(Self::locale(cx).text("wechat_copying_notice"));
                        window.push_notification(notice.id::<WechatCopyNotice>().autohide(false), cx);
                    });
                    task.await
                }
            };
            let _ = this.update_in(cx, |_this, window, cx| {
                window.remove_notification::<WechatCopyNotice>(cx);
                let locale = Self::locale(cx);
                let notice = match result {
                    Ok(0) => Notification::success(locale.text("wechat_copied_notice")),
                    Ok(missing) => {
                        Notification::warning(locale.format("wechat_copied_missing_notice", "count", &missing)).autohide(false)
                    }
                    Err(error) => Notification::error(locale.format("error_notice", "error", &error)),
                };
                window.push_notification(notice, cx);
            });
        })
        .detach();
    }

    /// 导出 PDF：始终以浅色纸面生成同源独立 HTML，交由离屏 WebView2 按 A4 版式静默打印为 PDF。
    pub(in crate::workspace) fn export_pdf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let title = self.document_title(locale);
        let default_name = format!(
            "{}.pdf",
            title.trim_end_matches(".md").trim_end_matches(".markdown")
        );
        let base_dir = self.asset_base_dir().filter(|p| p.is_dir());
        let start_dir = base_dir.clone().unwrap_or_default();
        let image_dirs = self.export_image_dirs();
        let md = self.export_source(cx);

        let dialog = cx.prompt_for_new_path(&start_dir, Some(&default_name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = dialog.await else {
                return;
            };
            let path = with_export_extension(raw_path.clone(), "pdf");
            if !may_write_to(&path, &raw_path, cx).await {
                return;
            }
            let _ = this.update_in(cx, |_this, window, cx| {
                window.push_notification(
                    Notification::info(Self::locale(cx).text("exporting_pdf_notice"))
                        .id::<PdfExportProgressNotice>()
                        .autohide(false),
                    cx,
                );
            });
            let ((html, headings), skipped) = cx
                .background_spawn(async move {
                    let skipped = RefCell::<BTreeSet<PathBuf>>::default();
                    let scope = ExportScope {
                        base_dir: base_dir.as_deref(),
                        extra_roots: &image_dirs,
                        locale,
                        skipped: Some(&skipped),
                    };
                    let rendered = export::render_pdf_html(&title, &md.read(), &scope);
                    (rendered, skipped.into_inner().len())
                })
                .await;
            let pdf_res =
                crate::export::printing::export_pdf(html, headings, path.clone(), cx).await;
            let _ = this.update_in(cx, |_this, window, cx| {
                window.remove_notification::<PdfExportProgressNotice>(cx);
                let locale = Self::locale(cx);
                match pdf_res {
                    Ok(()) => {
                        push_exported_notification(path, window, cx);
                        notify_skipped_images(skipped, window, cx);
                    }
                    Err(crate::export::printing::PdfError::MissingRuntime) => {
                        window.push_notification(
                            Notification::error(locale.text("pdf_webview2_missing")),
                            cx,
                        );
                    }
                    Err(crate::export::printing::PdfError::Timeout) => {
                        window.push_notification(
                            Notification::error(locale.text("pdf_timeout")),
                            cx,
                        );
                    }
                    Err(crate::export::printing::PdfError::Failed(error)) => {
                        let msg = locale.format("error_notice", "error", &error);
                        window.push_notification(Notification::error(msg), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 导出 Word (.docx)：
    /// 在后台线程用纯 Rust 引擎（mathra 公式、mermaid-svg 图表）编译为原生 ECMA-376 OOXML `.docx`（含原生可编辑 OMML 公式、双轨矢量图、高亮代码块与提示块）。
    pub(in crate::workspace) fn export_docx(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let title = self.document_title(locale);
        let stem = title
            .trim_end_matches(".md")
            .trim_end_matches(".markdown")
            .trim_end_matches(".txt");
        let default_name = format!("{stem}.docx");
        let base_dir = self.asset_base_dir().filter(|p| p.is_dir());
        let start_dir = base_dir.clone().unwrap_or_default();
        let image_dirs = self.export_image_dirs();
        let md = self.export_source(cx);

        let dialog = cx.prompt_for_new_path(&start_dir, Some(&default_name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(raw_path))) = dialog.await else {
                return;
            };
            let path = with_export_extension(raw_path.clone(), "docx");
            if !may_write_to(&path, &raw_path, cx).await {
                return;
            }
            let _ = this.update_in(cx, |_this, window, cx| {
                window.push_notification(
                    Notification::info(Self::locale(cx).text("exporting_docx_notice"))
                        .id::<DocxExportProgressNotice>()
                        .autohide(false),
                    cx,
                );
            });
            let write_res = cx
                .background_spawn({
                    let path = path.clone();
                    async move {
                        let skipped = RefCell::<BTreeSet<PathBuf>>::default();
                        let scope = ExportScope {
                            base_dir: base_dir.as_deref(),
                            extra_roots: &image_dirs,
                            locale,
                            skipped: Some(&skipped),
                        };
                        let bytes = crate::export::docx::render_docx(&title, &md.read(), &scope)?;
                        fileio::write_atomic(&path, &bytes).map_err(|e| e.to_string())?;
                        Ok::<_, String>(skipped.into_inner().len())
                    }
                })
                .await;
            let _ = this.update_in(cx, |_this, window, cx| {
                window.remove_notification::<DocxExportProgressNotice>(cx);
                let locale = Self::locale(cx);
                match write_res {
                    Ok(skipped) => {
                        push_exported_notification(path, window, cx);
                        notify_skipped_images(skipped, window, cx);
                    }
                    Err(error) => {
                        let msg = locale.format("error_notice", "error", &error);
                        window.push_notification(Notification::error(msg), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
