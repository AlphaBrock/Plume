//! 导出 PDF 与离屏 WebView2 公共宿主：
//! - Windows 下复用本机 Microsoft Edge WebView2 运行时，将与“导出 HTML”同源的独立页面按 A4 版式打印为 PDF
//! - `wv2::OffscreenWebView2` 同时被 `mermaid_engine`（复杂 SVG 光栅化）与本模块共用，
//!   共享同一个 WebView2 用户配置目录，避免重复创建 Win32 隐藏窗口与 COM 环境代码

use std::path::PathBuf;

use gpui_kit::AsyncApp;

use super::html::ExportHeading;

#[derive(Clone, Debug)]
pub enum PdfError {
    MissingRuntime,
    Timeout,
    Failed(String),
}

/// 将独立 HTML 页面按 A4 版式静默导出到 `output_path`（Windows 使用离屏 WebView2 `PrintToPdf`），
/// 并在生成后注入原生 PDF `/Outlines` 嵌套书签目录树（H1–H6）。
pub async fn export_pdf(
    html: String,
    headings: Vec<ExportHeading>,
    output_path: PathBuf,
    cx: &mut AsyncApp,
) -> Result<(), PdfError> {
    #[cfg(target_os = "windows")]
    {
        wv2::export_pdf(html, headings, output_path, cx).await
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (html, headings, output_path, cx);
        Err(PdfError::Failed("PDF export requires Windows WebView2".into()))
    }
}

#[cfg(target_os = "windows")]
pub(crate) mod wv2 {
    use std::cell::{Cell, RefCell};
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use futures::channel::oneshot;
    use futures::future::{Either, select};
    use gpui_kit::AsyncApp;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PRINT_ORIENTATION_PORTRAIT, CreateCoreWebView2EnvironmentWithOptions,
        ICoreWebView2, ICoreWebView2_2, ICoreWebView2_7, ICoreWebView2Controller, ICoreWebView2Environment,
        ICoreWebView2Environment6, ICoreWebView2EnvironmentOptions,
    };
    use webview2_com::{
        CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
        CreateCoreWebView2EnvironmentCompletedHandler, DOMContentLoadedEventHandler,
        NavigationCompletedEventHandler,
        PrintToPdfCompletedHandler,
    };
    use windows::Win32::Foundation::{E_POINTER, HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows::core::{BOOL, HSTRING, Interface, PCWSTR, w};

    use super::PdfError;
    use crate::storage;

    /// A4 纸张尺寸与页边距（单位：英寸，595.28×841.89pt，左右 48pt、上下 40pt）。
    const PAPER_W_IN: f64 = 595.28 / 72.0;
    const PAPER_H_IN: f64 = 841.89 / 72.0;
    const MARGIN_X_IN: f64 = 48.0 / 72.0;
    const MARGIN_Y_IN: f64 = 40.0 / 72.0;
    const INIT_TIMEOUT: Duration = Duration::from_secs(20);
    const PRINT_TIMEOUT: Duration = Duration::from_secs(60);

    type OnceSlot<T> = Rc<RefCell<Option<oneshot::Sender<T>>>>;

    static PDF_SEQ: AtomicU64 = AtomicU64::new(1);

    /// 事件驱动的一次性异步槽（零定时轮询唤醒），供 WebView2 COM 回调投递结果并带超时等待。
    fn oneshot_slot<T>() -> (OnceSlot<T>, oneshot::Receiver<T>) {
        let (tx, rx) = oneshot::channel();
        (Rc::new(RefCell::new(Some(tx))), rx)
    }

    fn send_slot<T>(slot: &OnceSlot<T>, value: T) -> Result<(), T> {
        match slot.borrow_mut().take() {
            Some(tx) => tx.send(value),
            None => Err(value),
        }
    }

    async fn wait_oneshot<T>(
        rx: oneshot::Receiver<T>,
        limit: Option<Duration>,
        cx: &mut AsyncApp,
    ) -> Option<T> {
        match limit {
            Some(dur) => {
                let timer = cx.background_executor().timer(dur);
                let mut rx = std::pin::pin!(rx);
                let mut timer = std::pin::pin!(timer);
                match select(rx.as_mut(), timer.as_mut()).await {
                    Either::Left((res, _)) => res.ok(),
                    Either::Right(_) => None,
                }
            }
            None => rx.await.ok(),
        }
    }

    /// 本地路径转为 `file:///` URL（WebView2 `NavigateToString` 有 2MB 上限，含图/JS 的页面必须写盘后以 URL 加载）。
    pub(crate) fn path_to_file_url(path: &Path) -> String {
        let mut url = String::from("file:///");
        for b in path.to_string_lossy().replace('\\', "/").bytes() {
            if b.is_ascii_alphanumeric() || b"/:-_.~".contains(&b) {
                url.push(b as char);
            } else {
                let _ = write!(url, "%{b:02X}");
            }
        }
        url
    }

    pub(crate) fn webview2_root_dir() -> PathBuf {
        let dir = storage::data_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("webview2");
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// 通用 WebView2 环境 + 控制器初始化（供离屏 PDF、复杂 SVG 光栅化与行内视频播放器复用）。
    pub(crate) async fn create_webview2(
        host: HWND,
        profile_dir: &Path,
        timeout: Duration,
        cx: &mut AsyncApp,
    ) -> Result<(ICoreWebView2Environment, ICoreWebView2Controller, ICoreWebView2), PdfError> {
        create_webview2_with_args(host, profile_dir, None, timeout, cx).await
    }

    /// 带可选 Chromium 命令行参数的 WebView2 环境初始化（例如为行内音视频播放器开启免手势自动播放）。
    /// 注意：传入不同 `additional_args` 的调用方应使用独立的 `profile_dir`，避免与既有环境冲突。
    pub(crate) async fn create_webview2_with_args(
        host: HWND,
        profile_dir: &Path,
        additional_args: Option<&str>,
        timeout: Duration,
        cx: &mut AsyncApp,
    ) -> Result<(ICoreWebView2Environment, ICoreWebView2Controller, ICoreWebView2), PdfError> {
        let _ = std::fs::create_dir_all(profile_dir);

        let env_options: Option<ICoreWebView2EnvironmentOptions> = additional_args.map(|args| {
            let opts = CoreWebView2EnvironmentOptions::default();
            unsafe {
                opts.set_additional_browser_arguments(args.to_string());
            }
            opts.into()
        });

        let (env_tx, env_rx) = oneshot_slot::<windows::core::Result<ICoreWebView2Environment>>();
        unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                &HSTRING::from(profile_dir.as_os_str()),
                env_options.as_ref(),
                &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env| {
                    let _ = send_slot(
                        &env_tx,
                        hr.and_then(|_| env.ok_or_else(|| windows::core::Error::from(E_POINTER))),
                    );
                    Ok(())
                })),
            )
        }
        .map_err(|_| PdfError::MissingRuntime)?;

        let env = wait_oneshot(env_rx, Some(timeout), cx)
            .await
            .ok_or(PdfError::Timeout)?
            .map_err(|_| PdfError::MissingRuntime)?;

        let (ctl_tx, ctl_rx) = oneshot_slot::<windows::core::Result<ICoreWebView2Controller>>();
        let ctl_handler =
            CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, ctl| {
                let result =
                    hr.and_then(|_| ctl.ok_or_else(|| windows::core::Error::from(E_POINTER)));
                // 若等待方已超时丢弃接收端，立即关闭迟到的孤儿控制器，避免 COM/WebView2 子进程资源泄漏
                if let Err(Ok(orphaned)) = send_slot(&ctl_tx, result) {
                    unsafe {
                        let _ = orphaned.Close();
                    }
                }
                Ok(())
            }));
        unsafe { env.CreateCoreWebView2Controller(host, &ctl_handler) }
            .map_err(|e| PdfError::Failed(e.to_string()))?;

        let controller = wait_oneshot(ctl_rx, Some(timeout), cx)
            .await
            .ok_or(PdfError::Timeout)?
            .map_err(|e| PdfError::Failed(e.to_string()))?;

        let web = unsafe { controller.CoreWebView2() }.map_err(|e| {
            unsafe {
                let _ = controller.Close();
            }
            PdfError::Failed(e.to_string())
        })?;

        Ok((env, controller, web))
    }

    /// 离屏隐藏 WebView2 宿主：释放时自动关闭 Controller、销毁隐藏窗口并清理临时 HTML 文件。
    pub(crate) struct OffscreenWebView2 {
        host: HWND,
        pub(crate) env: ICoreWebView2Environment,
        pub(crate) controller: ICoreWebView2Controller,
        pub(crate) web: ICoreWebView2,
        page_path: PathBuf,
    }

    impl OffscreenWebView2 {
        pub(crate) async fn create(
            page_path: PathBuf,
            width: i32,
            height: i32,
            cx: &mut AsyncApp,
        ) -> Result<Self, PdfError> {
            let profile_dir = webview2_root_dir().join("profile");

            let host = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    PCWSTR::null(),
                    WS_POPUP,
                    -20000,
                    -20000,
                    width,
                    height,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .map_err(|e| {
                let _ = std::fs::remove_file(&page_path);
                PdfError::Failed(e.to_string())
            })?;

            // 若初始化中途出错，确保销毁已建窗口并删除临时页面
            struct HostGuard {
                host: HWND,
                page: PathBuf,
                armed: bool,
            }
            impl Drop for HostGuard {
                fn drop(&mut self) {
                    if self.armed {
                        unsafe {
                            let _ = DestroyWindow(self.host);
                        }
                        let _ = std::fs::remove_file(&self.page);
                    }
                }
            }
            let mut guard = HostGuard {
                host,
                page: page_path.clone(),
                armed: true,
            };

            let (env, controller, web) =
                create_webview2(host, &profile_dir, INIT_TIMEOUT, cx).await?;

            unsafe {
                let _ = controller.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                });
                let _ = controller.SetIsVisible(true);
            }

            guard.armed = false;
            Ok(Self {
                host,
                env,
                controller,
                web,
                page_path,
            })
        }

        pub(crate) fn page_path(&self) -> &Path {
            &self.page_path
        }
    }

    impl Drop for OffscreenWebView2 {
        fn drop(&mut self) {
            unsafe {
                let _ = self.controller.Close();
                let _ = DestroyWindow(self.host);
            }
            let _ = std::fs::remove_file(&self.page_path);
        }
    }

    /// 正在打印的 PDF 临时文件，和目标文件在同一目录（替换才是原子的）；没用上时自动删掉
    struct PartialPdf(PathBuf);

    impl PartialPdf {
        fn beside(output: &Path) -> Self {
            let seq = PDF_SEQ.fetch_add(1, Ordering::Relaxed);
            let name = output.file_name().unwrap_or_default().to_string_lossy();
            Self(output.with_file_name(format!(".{name}.{}-{seq}.tmp.pdf", std::process::id())))
        }

        /// 加上书签目录，然后替换目标文件
        fn finish(self, headings: &[super::ExportHeading], output: &Path) -> std::io::Result<()> {
            if !headings.is_empty()
                && let Ok(raw) = std::fs::read(&self.0)
                && let Ok(Some(with_outlines)) = crate::export::pdf_outline::inject_pdf_outlines(&raw, headings)
            {
                // 写坏了宁可报错，也不要用半截文件换掉原来的
                std::fs::write(&self.0, with_outlines)?;
            }
            std::fs::rename(&self.0, output)
        }
    }

    impl Drop for PartialPdf {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn failed_print_keeps_the_previous_pdf() {
            let dir = std::env::temp_dir().join(format!("plume-pdf-partial-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let output = dir.join("报告.pdf");
            std::fs::write(&output, "old").unwrap();
            // 打印中途失败：临时文件清掉，原来的还在
            let partial = PartialPdf::beside(&output);
            std::fs::write(&partial.0, "half").unwrap();
            drop(partial);
            assert_eq!(std::fs::read(&output).unwrap(), b"old");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            // 打印成功：换成新的
            let partial = PartialPdf::beside(&output);
            std::fs::write(&partial.0, "new").unwrap();
            partial.finish(&[], &output).unwrap();
            assert_eq!(std::fs::read(&output).unwrap(), b"new");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    pub(super) async fn export_pdf(
        html: String,
        headings: Vec<super::ExportHeading>,
        output_path: PathBuf,
        cx: &mut AsyncApp,
    ) -> Result<(), PdfError> {
        let seq = PDF_SEQ.fetch_add(1, Ordering::Relaxed);
        let page_path =
            webview2_root_dir().join(format!("pdf-export-{}-{seq}.html", std::process::id()));
        std::fs::write(&page_path, html).map_err(|e| PdfError::Failed(e.to_string()))?;

        let view = OffscreenWebView2::create(page_path, 800, 1000, cx).await?;

        let (nav_tx, nav_rx) = oneshot_slot::<bool>();
        let mut token = 0i64;
        let dom_ready = Rc::new(Cell::new(false));
        unsafe {
            if let Ok(web2) = view.web.cast::<ICoreWebView2_2>() {
                let ready = dom_ready.clone();
                let mut dom_token = 0i64;
                let _ = web2.add_DOMContentLoaded(
                    &DOMContentLoadedEventHandler::create(Box::new(move |_, _| {
                        ready.set(true);
                        Ok(())
                    })),
                    &mut dom_token,
                );
            }
            // 导出 PDF 渲染纯静态页面：强制禁用脚本与消息通道，防止不可信 Markdown 中的内联事件处理器（如 onerror/onload）执行 JS
            if let Ok(web_settings) = view.web.Settings() {
                let _ = web_settings.SetIsScriptEnabled(false);
                let _ = web_settings.SetIsWebMessageEnabled(false);
            }
            view.web
                .add_NavigationCompleted(
                    &NavigationCompletedEventHandler::create(Box::new(move |_, args| {
                        let mut ok = BOOL(0);
                        if let Some(a) = args {
                            let _ = a.IsSuccess(&mut ok);
                        }
                        let _ = send_slot(&nav_tx, ok.as_bool());
                        Ok(())
                    })),
                    &mut token,
                )
                .map_err(|e| PdfError::Failed(e.to_string()))?;
            view.web
                .Navigate(&HSTRING::from(path_to_file_url(view.page_path())))
                .map_err(|e| PdfError::Failed(e.to_string()))?;
        }

        match wait_oneshot(nav_rx, Some(INIT_TIMEOUT), cx).await {
            Some(true) => {}
            Some(false) => return Err(PdfError::Failed("navigation failed".into())),
            // 正文早就排好了，只是有远程图片一直没下完：不等了，缺着图也比整个导不出来强
            None if dom_ready.get() => unsafe {
                let _ = view.web.Stop();
            },
            None => return Err(PdfError::Timeout),
        }

        // 等图片与内嵌 SVG 解码稳定后再分页输出
        cx.background_executor()
            .timer(Duration::from_millis(300))
            .await;

        let settings = unsafe {
            let env6: ICoreWebView2Environment6 = view
                .env
                .cast()
                .map_err(|e| PdfError::Failed(e.to_string()))?;
            let p = env6
                .CreatePrintSettings()
                .map_err(|e| PdfError::Failed(e.to_string()))?;
            let _ = p.SetOrientation(COREWEBVIEW2_PRINT_ORIENTATION_PORTRAIT);
            let _ = p.SetPageWidth(PAPER_W_IN);
            let _ = p.SetPageHeight(PAPER_H_IN);
            let _ = p.SetMarginLeft(MARGIN_X_IN);
            let _ = p.SetMarginRight(MARGIN_X_IN);
            let _ = p.SetMarginTop(MARGIN_Y_IN);
            let _ = p.SetMarginBottom(MARGIN_Y_IN);
            let _ = p.SetScaleFactor(1.0);
            let _ = p.SetShouldPrintBackgrounds(true);
            let _ = p.SetShouldPrintHeaderAndFooter(false);
            p
        };

        // 先打印到同目录的临时文件，成功后再替换：中途失败时用户原来的那份 PDF 还在
        let partial = PartialPdf::beside(&output_path);
        let (done_tx, done_rx) = oneshot_slot::<bool>();
        unsafe {
            let web7: ICoreWebView2_7 = view
                .web
                .cast()
                .map_err(|e| PdfError::Failed(e.to_string()))?;
            web7.PrintToPdf(
                &HSTRING::from(partial.0.as_os_str()),
                &settings,
                &PrintToPdfCompletedHandler::create(Box::new(move |hr, ok| {
                    let _ = send_slot(&done_tx, hr.is_ok() && ok);
                    Ok(())
                })),
            )
            .map_err(|e| PdfError::Failed(e.to_string()))?;
        }

        match wait_oneshot(done_rx, Some(PRINT_TIMEOUT), cx).await {
            Some(true) if partial.0.is_file() => cx
                .background_executor()
                .spawn(async move { partial.finish(&headings, &output_path) })
                .await
                .map_err(|e| PdfError::Failed(e.to_string())),
            Some(_) => Err(PdfError::Failed("PrintToPdf failed".into())),
            None => Err(PdfError::Timeout),
        }
    }
}
