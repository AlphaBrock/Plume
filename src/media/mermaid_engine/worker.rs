//! 离屏 WebView2 渲染工作线程：只做复杂 SVG 图片的浏览器级光栅化（事件驱动零轮询，空闲 8 秒或关文档时立即释放）。

use std::time::{Duration, Instant};

use gpui_kit::AsyncApp;

use crate::media::image_cache;
use crate::media::mermaid_engine::{ENGINE, INBOX, INBOX_WAKE, RenderJob, webview2_disabled};

/// 离线光栅化驱动页：只含下面的 `plumeRasterSvg` 脚本。
pub(super) fn build_svg_driver_html() -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>body{{font-family:\"Microsoft YaHei UI\",sans-serif}}</style></head><body><script>{DRIVER_JS}</script></body></html>"
    )
}

const DRIVER_JS: &str = r#"
const FONT = '"Microsoft YaHei UI", sans-serif';
function send(msg) {
  if (window.chrome && window.chrome.webview) {
    window.chrome.webview.postMessage(msg);
  }
}
// 复杂 SVG（含 @font-face / foreignObject / feDisplacementMap 等）高保真 2× 浏览器光栅化。
async function plumeRasterSvg(id, svgBase64, maxW, scale) {
  try {
    const bin = atob(svgBase64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    const svgText = new TextDecoder('utf-8').decode(bytes);
    const doc = new DOMParser().parseFromString(svgText, 'image/svg+xml');
    const root = doc.documentElement;
    if (!root || root.tagName.toLowerCase() !== 'svg') {
      throw new Error('Invalid SVG root');
    }
    const vbAttr = (root.getAttribute('viewBox') || '').trim();
    const vb = vbAttr ? vbAttr.split(/[\s,]+/).map(Number) : [];
    const parseAbsDim = (v) => {
      if (!v) return 0;
      const t = v.trim();
      if (!t || t.endsWith('%')) return 0;
      const n = parseFloat(t);
      return Number.isFinite(n) && n > 0 ? n : 0;
    };
    let rawW = parseAbsDim(root.getAttribute('width'));
    let rawH = parseAbsDim(root.getAttribute('height'));
    if (!(rawW > 0) && vb.length >= 4 && Number.isFinite(vb[2]) && vb[2] > 0) rawW = vb[2];
    if (!(rawH > 0) && vb.length >= 4 && Number.isFinite(vb[3]) && vb[3] > 0) rawH = vb[3];
    if (!(rawW > 0 && rawH > 0)) {
      rawW = 800;
      rawH = 500;
    }
    if (!vbAttr) {
      root.setAttribute('viewBox', '0 0 ' + rawW + ' ' + rawH);
    }
    const fit = rawW > maxW ? (maxW / rawW) : 1.0;
    const logicalW = Math.max(1, rawW * fit);
    const logicalH = Math.max(1, rawH * fit);
    // 等比约束最大边长 3200px，避免超长/超宽 SVG 单轴截断变形
    const effScale = Math.max(0.01, Math.min(scale, 3200 / logicalW, 3200 / logicalH));
    const pxW = Math.max(1, Math.min(3200, Math.round(logicalW * effScale)));
    const pxH = Math.max(1, Math.min(3200, Math.round(logicalH * effScale)));
    root.setAttribute('width', String(pxW));
    root.setAttribute('height', String(pxH));
    const serialized = new XMLSerializer().serializeToString(root);
    const outBytes = new TextEncoder().encode(serialized);
    let outBin = '';
    for (let i = 0; i < outBytes.length; i += 8192) {
      outBin += String.fromCharCode.apply(null, outBytes.subarray(i, i + 8192));
    }
    const img = new Image();
    img.width = pxW;
    img.height = pxH;
    const loaded = new Promise((resolve, reject) => {
      img.onload = () => resolve();
      img.onerror = () => reject(new Error('SVG image load failed'));
    });
    img.src = 'data:image/svg+xml;base64,' + btoa(outBin);
    await loaded;
    if (typeof img.decode === 'function') {
      try { await img.decode(); } catch (_) {}
    }
    // 使用短定时器替代 requestAnimationFrame，避免离屏隐藏 WebView2 被 DWM 节流挂起
    await new Promise(r => setTimeout(r, 40));
    const canvas = document.createElement('canvas');
    canvas.width = pxW;
    canvas.height = pxH;
    const ctx = canvas.getContext('2d');
    const bg = root.style && (root.style.backgroundColor || root.style.background);
    if (bg && bg !== 'transparent' && bg !== 'none') {
      ctx.fillStyle = bg;
      ctx.fillRect(0, 0, pxW, pxH);
    }
    ctx.drawImage(img, 0, 0, pxW, pxH);
    const dataUrl = canvas.toDataURL('image/png');
    const png = dataUrl.split(',')[1] || '';
    if (!png) throw new Error('Empty PNG output');
    send('ok:' + id + ':' + JSON.stringify({ png, w: logicalW, h: logicalH }));
  } catch (e) {
    send('err:' + id + ':' + String((e && e.message) || e));
  }
}
send('ready');
"#;

fn push_inbox(message: String) {
    INBOX.with(|i| i.borrow_mut().push_back(message));
    INBOX_WAKE.with(|w| {
        if let Some(tx) = w.borrow().as_ref() {
            let _ = tx.unbounded_send(());
        }
    });
}

pub(super) fn parse_answer(message: &str, id: u64) -> Option<Result<String, String>> {
    if let Some(svg) = message.strip_prefix(&format!("ok:{id}:")) {
        return Some(Ok(svg.to_string()));
    }
    message
        .strip_prefix(&format!("err:{id}:"))
        .map(|err| Err(err.trim().to_string()))
}

async fn receive_inbox<T>(
    limit: Duration,
    cx: &mut AsyncApp,
    mut accept: impl FnMut(&str) -> Option<T>,
) -> Option<T> {
    use futures::StreamExt as _;
    use futures::future::{Either, select};

    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    INBOX_WAKE.with(|w| *w.borrow_mut() = Some(tx));
    struct WakeGuard;
    impl Drop for WakeGuard {
        fn drop(&mut self) {
            INBOX_WAKE.with(|w| *w.borrow_mut() = None);
        }
    }
    let _guard = WakeGuard;

    let deadline = Instant::now() + limit;
    loop {
        while let Some(msg) = INBOX.with(|i| i.borrow_mut().pop_front()) {
            if let Some(val) = accept(&msg) {
                return Some(val);
            }
        }
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if remaining.is_zero() {
            return None;
        }
        let recv = rx.next();
        let timer = cx.background_executor().timer(remaining);
        let mut recv = std::pin::pin!(recv);
        let mut timer = std::pin::pin!(timer);
        match select(recv.as_mut(), timer.as_mut()).await {
            Either::Left((Some(()), _)) => {
                while rx.try_recv().is_ok() {}
            }
            Either::Left((None, _)) | Either::Right(_) => return None,
        }
    }
}

/// 将 `image_cache` 发现的复杂 SVG（含 `@font-face` / `<feDisplacementMap>` / `<foreignObject>` 等）
/// 投递到共享离屏 WebView2 工作线程升级为浏览器级 2× 光栅图；无待办时零开销直接返回。
pub fn drain_svg_raster_queue(cx: &mut gpui_kit::App) {
    // 还没到重试的时候：任务留在队列里，到时候再取
    let waiting = ENGINE.with(|s| s.borrow().webview2_retry_at.is_some_and(|at| std::time::Instant::now() < at));
    if waiting {
        return;
    }
    let pending = image_cache::take_browser_svg_upgrades();
    if pending.is_empty() || webview2_disabled() {
        return;
    }
    let mut should_spawn = false;
    ENGINE.with(|s| {
        let mut s = s.borrow_mut();
        for (cache_key, svg_bytes) in pending {
            if s.enqueue(RenderJob { cache_key, svg_bytes }) {
                should_spawn = true;
            }
        }
    });
    if should_spawn {
        cx.spawn(async move |cx| run_webview2_worker(cx).await).detach();
    }
}

/// WebView2 启动失败（刚开机、正在更新时常见）后隔这么久再试。期间照常显示初版的图
const WEBVIEW2_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(60);

pub(super) async fn run_webview2_worker(cx: &mut AsyncApp) {
    #[cfg(not(target_os = "windows"))]
    {
        ENGINE.with(|s| {
            let mut s = s.borrow_mut();
            s.webview2_retry_at = Some(std::time::Instant::now() + WEBVIEW2_RETRY_DELAY);
            s.queue.clear();
            s.worker_running = false;
        });
        let _ = cx;
        return;
    }

    #[cfg(target_os = "windows")]
    {
        use futures::StreamExt as _;
        use futures::future::{Either, select};

        let (queue_tx, mut queue_rx) = futures::channel::mpsc::unbounded::<()>();
        ENGINE.with(|s| s.borrow_mut().queue_tx = Some(queue_tx));
        struct WorkerGuard;
        impl Drop for WorkerGuard {
            fn drop(&mut self) {
                ENGINE.with(|s| {
                    let mut s = s.borrow_mut();
                    s.queue_tx = None;
                    s.worker_running = false;
                    s.close_requested = false;
                });
            }
        }
        let _worker_guard = WorkerGuard;

        const WEBVIEW2_IDLE_TIMEOUT: Duration = Duration::from_secs(8);
        let mut view: Option<wv2::OffscreenView> = None;
        let mut req_id: u64 = 0;

        loop {
            let (next_job, should_close) = ENGINE.with(|s| {
                let mut st = s.borrow_mut();
                if st.close_requested && st.queue.is_empty() {
                    st.close_requested = false;
                    return (None, true);
                }
                (st.queue.pop_front(), false)
            });
            if should_close {
                drop(view);
                return;
            }
            let Some(job) = next_job else {
                if view.is_none() {
                    return;
                }
                // 空闲 8 秒或收到关文档释放信号时立刻销毁离屏 WebView2 进程，使用事件通道挂起，零定时轮询唤醒
                while queue_rx.try_recv().is_ok() {}
                let (idle_empty, close_now) = ENGINE.with(|s| {
                    let st = s.borrow();
                    (st.queue.is_empty(), st.close_requested)
                });
                if close_now && idle_empty {
                    drop(view);
                    return;
                }
                if idle_empty {
                    let recv = queue_rx.next();
                    let timer = cx.background_executor().timer(WEBVIEW2_IDLE_TIMEOUT);
                    let mut recv = std::pin::pin!(recv);
                    let mut timer = std::pin::pin!(timer);
                    match select(recv.as_mut(), timer.as_mut()).await {
                        Either::Right(_) => {
                            if ENGINE.with(|s| s.borrow().queue.is_empty()) {
                                view = None;
                            }
                        }
                        Either::Left(_) => {
                            let close_after_wake = ENGINE.with(|s| {
                                let mut st = s.borrow_mut();
                                if st.close_requested && st.queue.is_empty() {
                                    st.close_requested = false;
                                    true
                                } else {
                                    false
                                }
                            });
                            if close_after_wake {
                                view = None;
                            }
                        }
                    }
                }
                continue;
            };

            if view.is_none() {
                match wv2::OffscreenView::open(cx).await {
                    Ok(v) => view = Some(v),
                    Err(_) => {
                        let unfinished = ENGINE.with(|s| {
                            let mut s = s.borrow_mut();
                            s.webview2_retry_at = Some(std::time::Instant::now() + WEBVIEW2_RETRY_DELAY);
                            s.worker_running = false;
                            std::mem::take(&mut s.queue)
                        });
                        // 排着的都放回去，重试时一起画
                        for job in std::iter::once(job).chain(unfinished) {
                            image_cache::queue_browser_svg_upgrade(job.cache_key, job.svg_bytes);
                        }
                        cx.update(|cx| cx.refresh_windows());
                        image_cache::notify_ui_refresh();
                        return;
                    }
                }
            }

            let Some(v) = view.as_ref() else {
                continue;
            };
            req_id += 1;
            {
                let RenderJob { cache_key, svg_bytes } = job;
                let b64 = image_cache::encode_base64(&svg_bytes);
                let js_b64 = serde_json::to_string(&b64).unwrap_or_else(|_| "\"\"".to_string());
                v.execute_script(&format!("plumeRasterSvg({req_id}, {js_b64}, 760, 2)"));
                if let Some(Ok(json)) =
                    receive_inbox(Duration::from_secs(15), cx, |m| parse_answer(m, req_id)).await
                    && let Ok(val) = serde_json::from_str::<serde_json::Value>(&json)
                {
                    let png_b64 = val.get("png").and_then(|v| v.as_str()).unwrap_or("");
                    let lw = val.get("w").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                    let lh = val.get("h").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                    if let Some(png_bytes) = image_cache::decode_base64_str(png_b64)
                        && lw > 0.0
                        && lh > 0.0
                    {
                        cx.background_executor()
                            .spawn(async move {
                                let _ = image_cache::upgrade_browser_svg(
                                    &cache_key,
                                    &svg_bytes,
                                    &png_bytes,
                                    lw,
                                    lh,
                                );
                            })
                            .detach();
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod wv2 {
    use std::time::Duration;

    use gpui_kit::AsyncApp;
    use webview2_com::{ExecuteScriptCompletedHandler, WebMessageReceivedEventHandler};
    use windows::core::{HSTRING, PWSTR};

    use crate::export::printing::wv2::{OffscreenWebView2, path_to_file_url, webview2_root_dir};

    const INIT_TIMEOUT: Duration = Duration::from_secs(20);

    pub struct OffscreenView {
        host: OffscreenWebView2,
    }

    impl OffscreenView {
        pub async fn open(cx: &mut AsyncApp) -> Result<Self, String> {
            let page_path =
                webview2_root_dir().join(format!("svg-driver-{}.html", std::process::id()));
            let page_for_write = page_path.clone();
            // 驱动页落盘放在后台线程，不阻塞滚动帧
            cx.background_executor()
                .spawn(async move {
                    std::fs::write(&page_for_write, super::build_svg_driver_html()).map_err(|e| e.to_string())
                })
                .await?;
            super::INBOX.with(|i| i.borrow_mut().clear());

            let host = OffscreenWebView2::create(page_path, 1280, 1024, cx)
                .await
                .map_err(|e| format!("WebView2 init failed: {e:?}"))?;

            let mut token = 0i64;
            unsafe {
                host.web
                    .add_WebMessageReceived(
                        &WebMessageReceivedEventHandler::create(Box::new(|_, args| {
                            if let Some(a) = args {
                                let mut raw = PWSTR::null();
                                if a.TryGetWebMessageAsString(&mut raw).is_ok() {
                                    super::push_inbox(webview2_com::take_pwstr(raw));
                                }
                            }
                            Ok(())
                        })),
                        &mut token,
                    )
                    .map_err(|e| format!("WebMessageReceived hook failed: {e}"))?;
                host.web
                    .Navigate(&HSTRING::from(path_to_file_url(host.page_path())))
                    .map_err(|e| format!("WebView2 Navigate failed: {e}"))?;
            }

            match super::receive_inbox(INIT_TIMEOUT, cx, |m| (m == "ready").then_some(())).await {
                Some(()) => Ok(Self { host }),
                None => Err("SVG driver page did not signal ready".to_string()),
            }
        }

        pub fn execute_script(&self, js: &str) {
            unsafe {
                let _ = self.host.web.ExecuteScript(
                    &HSTRING::from(js),
                    &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))),
                );
            }
        }
    }
}

