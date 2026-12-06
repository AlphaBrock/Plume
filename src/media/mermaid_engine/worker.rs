//! 离屏 WebView2 共享渲染工作线程（官方 Mermaid v11 + MathJax 3.2，事件驱动零轮询）。

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::AsyncApp;

use crate::media::image_cache;
use super::*;
use super::math::{parse_math_batch, take_math_disk_prune_flag, write_disk_math_with_prune};
use super::mermaid::rasterize_official_svg;

/// 解压内嵌的官方 Mermaid v11.17.2 和 MathJax 3.2.2 脚本并组装离线渲染 HTML 页面。
pub fn build_mermaid_driver_html() -> Result<String, String> {
    let inflate = |bytes: &[u8], name: &str| -> Result<String, String> {
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(bytes)
            .map_err(|e| format!("failed to inflate {name}: {e:?}"))?;
        String::from_utf8(raw).map_err(|e| e.to_string())
    };
    let js = inflate(MERMAID_BUNDLE_ZLIB, "mermaid.js")?;
    let mathjax = inflate(MATHJAX_BUNDLE_ZLIB, "mathjax.js")?;
    Ok(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>body{{font-family:\"Microsoft YaHei UI\",sans-serif}}</style></head><body><script>{MATHJAX_CONFIG_JS}</script><script>{mathjax}</script><script>{js}</script><script>{DRIVER_JS}</script></body></html>"
    ))
}

/// MathJax 不自动排版整页、不出菜单；fontCache 关掉让每个 SVG 自带字形，单独拿出来也能画。
const MATHJAX_CONFIG_JS: &str = r#"
window.MathJax = {
  startup: { typeset: false },
  options: { enableMenu: false },
  svg: { fontCache: 'none', mtextInheritFont: true }
};
"#;

const DRIVER_JS: &str = r#"
const FONT = '"Microsoft YaHei UI", sans-serif';
function send(msg) {
  if (window.chrome && window.chrome.webview) {
    window.chrome.webview.postMessage(msg);
  }
}
async function plumeRenderMermaid(id, src, dark) {
  let out;
  try {
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: 'strict',
      theme: dark ? 'dark' : 'default',
      fontFamily: FONT,
      htmlLabels: false,
      flowchart: { htmlLabels: false },
      class: { htmlLabels: false },
      state: { htmlLabels: false },
      suppressErrorRendering: true,
    });
    const { svg } = await mermaid.render('mmd_' + id, src);
    const doc = new DOMParser().parseFromString(svg, 'image/svg+xml');
    const root = doc.documentElement;
    if (!root || root.tagName.toLowerCase() !== 'svg') {
      throw new Error('Invalid SVG output from Mermaid');
    }
    if (root.querySelector('foreignObject')) {
      throw new Error('foreignObject not supported by SVG rasterizer');
    }
    const vb = (root.getAttribute('viewBox') || '').trim().split(/[\s,]+/).map(Number);
    const w = (vb.length >= 4 && vb[2] > 0) ? vb[2] : parseFloat(root.getAttribute('width') || '0');
    const h = (vb.length >= 4 && vb[3] > 0) ? vb[3] : parseFloat(root.getAttribute('height') || '0');
    if (!(w > 0 && h > 0)) {
      throw new Error('Diagram has invalid dimensions');
    }
    root.setAttribute('width', String(Math.ceil(w)));
    root.setAttribute('height', String(Math.ceil(h)));
    root.removeAttribute('style');
    out = 'ok:' + id + ':' + new XMLSerializer().serializeToString(root);
  } catch (e) {
    out = 'err:' + id + ':' + String((e && e.message) || e);
  }
  for (const elId of ['dmmd_' + id, 'mmd_' + id]) {
    document.getElementById(elId)?.remove();
  }
  send(out);
}
// 一批公式：items 是 [tex, display] 数组；回答 JSON 数组，每项 {svg} 或 {err}。
// SVG 按 16px 字号定宽高；data-plume-w/h/d 是以 em 计的宽、总高、基线下深度。
function plumeRenderMath(id, items) {
  const out = items.map(([tex, display]) => {
    try {
      const node = MathJax.tex2svg(tex, { display: !!display });
      const svg = node.querySelector('svg');
      if (!svg) throw new Error('MathJax produced no SVG');
      const bad = svg.querySelector('[data-mjx-error]');
      if (bad) return { err: bad.getAttribute('data-mjx-error') || 'TeX error' };
      const vb = (svg.getAttribute('viewBox') || '').trim().split(/[\s,]+/).map(Number);
      if (vb.length < 4 || !(vb[2] > 0) || !(vb[3] > 0)) throw new Error('Formula has invalid size');
      const w = vb[2] / 1000, h = vb[3] / 1000, d = Math.max(0, (vb[3] + vb[1]) / 1000);
      svg.setAttribute('width', String(w * 16));
      svg.setAttribute('height', String(h * 16));
      svg.removeAttribute('style');
      svg.setAttribute('data-plume-w', String(w));
      svg.setAttribute('data-plume-h', String(h));
      svg.setAttribute('data-plume-d', String(d));
      return { svg: new XMLSerializer().serializeToString(svg) };
    } catch (e) {
      return { err: String((e && e.message) || e) };
    }
  });
  send('ok:' + id + ':' + JSON.stringify(out));
}
// 导出 Word (.docx) 专用：将一批 LaTeX 公式批量转为标准 MathML，供 Rust 编译为原生 Word OMML 公式。
function plumeRenderMathMl(id, items) {
  const out = items.map(([tex, display]) => {
    try {
      if (typeof MathJax.tex2mml !== 'function') return { err: 'tex2mml unavailable' };
      const mml = MathJax.tex2mml(tex, { display: !!display });
      if (!mml || mml.indexOf('data-mjx-error') >= 0) return { err: 'TeX error' };
      return { mml };
    } catch (e) {
      return { err: String((e && e.message) || e) };
    }
  });
  send('ok:' + id + ':' + JSON.stringify(out));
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
const mathReady = (window.MathJax && MathJax.startup && MathJax.startup.promise) || Promise.resolve();
mathReady.then(() => send('ready'), () => send('ready'));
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
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return None;
        };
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
    let pending = image_cache::take_browser_svg_upgrades();
    if pending.is_empty() || webview2_disabled() {
        return;
    }
    let unavailable = ENGINE.with(|s| s.borrow().webview2_unavailable);
    if unavailable {
        return;
    }
    let mut should_spawn = false;
    ENGINE.with(|s| {
        let mut s = s.borrow_mut();
        for (cache_key, svg_bytes) in pending {
            if s.enqueue(RenderJob {
                key: 0,
                kind: JobKind::SvgRaster {
                    cache_key,
                    svg_bytes,
                },
            }) {
                should_spawn = true;
            }
        }
    });
    if should_spawn {
        cx.spawn(async move |cx| run_webview2_worker(cx).await).detach();
    }
}

/// 导出 Word (.docx) 前批量预渲染全部公式的 MathML（供原生 OMML）与未缓存的官方浅色 Mermaid v11 SVG。
/// 若文档不含公式/图表或当前环境无 WebView2，则零开销直接返回（由纯 Rust 回退引擎无缝接管）。
pub async fn preload_for_docx(
    spec: crate::export::docx::DocxPreloadSpec,
    cx: &mut AsyncApp,
) -> crate::export::docx::DocxPreloaded {
    let mut preloaded = crate::export::docx::DocxPreloaded::default();
    if spec.formulas.is_empty() && spec.diagrams.is_empty() {
        return preloaded;
    }

    let mut missing_diagrams = Vec::new();
    for src in spec.diagrams {
        let key = super::mermaid::diagram_cache_key(&src, false);
        if let Some(svg) = read_disk_svg(key).and_then(|b| String::from_utf8(b).ok()) {
            preloaded.mermaid_svg.insert(src, svg);
        } else {
            missing_diagrams.push(src);
        }
    }

    if (spec.formulas.is_empty() && missing_diagrams.is_empty()) || webview2_disabled() {
        return preloaded;
    }
    let unavailable = ENGINE.with(|s| s.borrow().webview2_unavailable);
    if unavailable {
        return preloaded;
    }

    let (tx, rx) = futures::channel::oneshot::channel();
    let spawn = ENGINE.with(|s| {
        s.borrow_mut().enqueue(RenderJob {
            key: 0,
            kind: JobKind::DocxPreload {
                formulas: spec.formulas,
                diagrams: missing_diagrams,
                reply: tx,
            },
        })
    });
    if spawn {
        cx.spawn(async move |cx| run_webview2_worker(cx).await).detach();
    }
    if let Ok(done) = rx.await {
        preloaded.mathml.extend(done.mathml);
        preloaded.mermaid_svg.extend(done.mermaid_svg);
    }
    preloaded
}

pub(super) async fn run_webview2_worker(cx: &mut AsyncApp) {
    #[cfg(not(target_os = "windows"))]
    {
        ENGINE.with(|s| {
            let mut s = s.borrow_mut();
            s.webview2_unavailable = true;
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
                });
            }
        }
        let _worker_guard = WorkerGuard;

        let mut view: Option<wv2::OffscreenView> = None;
        let mut req_id: u64 = 0;

        loop {
            let next_batch = ENGINE.with(|s| {
                let mut s = s.borrow_mut();
                let first = s.queue.pop_front()?;
                let mut batch = vec![first];
                if matches!(batch[0].kind, JobKind::Math { .. }) {
                    while batch.len() < MATH_BATCH
                        && matches!(s.queue.front(), Some(RenderJob { kind: JobKind::Math { .. }, .. }))
                    {
                        batch.extend(s.queue.pop_front());
                    }
                }
                Some(batch)
            });
            let Some(batch) = next_batch else {
                if view.is_none() {
                    return;
                }
                // 空闲 45 秒后释放离屏 WebView2 进程，使用事件通道挂起，零定时轮询唤醒
                while queue_rx.try_recv().is_ok() {}
                if ENGINE.with(|s| s.borrow().queue.is_empty()) {
                    let recv = queue_rx.next();
                    let timer = cx.background_executor().timer(Duration::from_secs(45));
                    let mut recv = std::pin::pin!(recv);
                    let mut timer = std::pin::pin!(timer);
                    if let Either::Right(_) = select(recv.as_mut(), timer.as_mut()).await {
                        if ENGINE.with(|s| s.borrow().queue.is_empty()) {
                            view = None;
                        }
                    }
                }
                continue;
            };

            if view.is_none() {
                match wv2::OffscreenView::open(cx).await {
                    Ok(v) => view = Some(v),
                    Err(_) => {
                        ENGINE.with(|s| {
                            let mut s = s.borrow_mut();
                            s.webview2_unavailable = true;
                            s.queue.clear();
                            s.drawing.clear();
                            s.worker_running = false;
                        });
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
            ENGINE.with(|s| s.borrow_mut().drawing = batch.iter().map(|j| j.key).collect());

            if let JobKind::Math { .. } = batch[0].kind {
                let items: Vec<(&str, bool)> = batch
                    .iter()
                    .filter_map(|j| match &j.kind {
                        JobKind::Math { tex, display } => Some((tex.as_str(), *display)),
                        _ => None,
                    })
                    .collect();
                let js_items = serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string());
                v.execute_script(&format!("plumeRenderMath({req_id}, {js_items})"));
                let answer = receive_inbox(Duration::from_secs(20), cx, |m| parse_answer(m, req_id)).await;
                let results = match answer {
                    Some(Ok(json)) => parse_math_batch(&json, batch.len()),
                    Some(Err(err)) => batch.iter().map(|_| Err(err.clone())).collect(),
                    None => batch
                        .iter()
                        .map(|_| Err("MathJax render timed out".to_string()))
                        .collect(),
                };
                let mut to_persist: Vec<(u64, Arc<MathSvg>)> = Vec::new();
                for (job, res) in batch.iter().zip(results) {
                    let res = res.map(Arc::new);
                    if let Ok(svg) = &res {
                        to_persist.push((job.key, svg.clone()));
                    }
                    ENGINE.with(|s| s.borrow_mut().insert_math(job.key, res));
                }
                if !to_persist.is_empty() {
                    let need_prune = take_math_disk_prune_flag();
                    cx.background_executor()
                        .spawn(async move {
                            for (idx, (key, svg)) in to_persist.into_iter().enumerate() {
                                write_disk_math_with_prune(key, &svg, need_prune && idx == 0);
                            }
                        })
                        .detach();
                }
                ENGINE.with(|s| s.borrow_mut().drawing.clear());
                image_cache::notify_ui_refresh();
                continue;
            }
            let Some(job) = batch.into_iter().next() else {
                continue;
            };
            if let JobKind::SvgRaster {
                cache_key,
                svg_bytes,
            } = job.kind
            {
                let b64 = image_cache::encode_base64(&svg_bytes);
                let js_b64 = serde_json::to_string(&b64).unwrap_or_else(|_| "\"\"".to_string());
                v.execute_script(&format!("plumeRasterSvg({req_id}, {js_b64}, 760, 2)"));
                if let Some(Ok(json)) =
                    receive_inbox(Duration::from_secs(15), cx, |m| parse_answer(m, req_id)).await
                {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&json) {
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
                ENGINE.with(|s| s.borrow_mut().drawing.clear());
                continue;
            }
            if let JobKind::DocxPreload {
                formulas,
                diagrams,
                reply,
            } = job.kind
            {
                let mut result = crate::export::docx::DocxPreloaded::default();
                if !formulas.is_empty() {
                    let js_items =
                        serde_json::to_string(&formulas).unwrap_or_else(|_| "[]".to_string());
                    v.execute_script(&format!("plumeRenderMathMl({req_id}, {js_items})"));
                    if let Some(Ok(json)) =
                        receive_inbox(Duration::from_secs(20), cx, |m| parse_answer(m, req_id))
                            .await
                    {
                        if let Ok(entries) = serde_json::from_str::<Vec<serde_json::Value>>(&json) {
                            for (key, val) in formulas.into_iter().zip(entries) {
                                if let Some(mml) = val.get("mml").and_then(|v| v.as_str()) {
                                    result.mathml.insert(key, mml.to_string());
                                }
                            }
                        }
                    }
                }
                for src in diagrams {
                    req_id += 1;
                    let js_src =
                        serde_json::to_string(&src).unwrap_or_else(|_| "\"\"".to_string());
                    v.execute_script(&format!("plumeRenderMermaid({req_id}, {js_src}, false)"));
                    if let Some(Ok(svg)) =
                        receive_inbox(Duration::from_secs(15), cx, |m| parse_answer(m, req_id))
                            .await
                    {
                        let key = super::mermaid::diagram_cache_key(&src, false);
                        let prune = take_disk_prune_flag();
                        let svg_bytes = svg.as_bytes().to_vec();
                        cx.background_executor()
                            .spawn(async move { write_disk_svg_with_prune(key, &svg_bytes, prune) })
                            .detach();
                        result.mermaid_svg.insert(src, svg);
                    }
                }
                ENGINE.with(|s| s.borrow_mut().drawing.clear());
                let _ = reply.send(result);
                continue;
            }
            let JobKind::Mermaid { source, dark } = &job.kind else {
                continue;
            };

            let js_src = serde_json::to_string(source).unwrap_or_else(|_| "\"\"".to_string());
            v.execute_script(&format!(
                "plumeRenderMermaid({req_id}, {js_src}, {})",
                dark
            ));
            let answer = receive_inbox(Duration::from_secs(15), cx, |m| parse_answer(m, req_id))
                .await
                .unwrap_or_else(|| Err("Mermaid render timed out".to_string()));

            let entry = match answer {
                Ok(svg) => {
                    let svg_bytes = svg.into_bytes();
                    let prune = take_disk_prune_flag();
                    let job_key = job.key;
                    let rasterized = cx
                        .background_executor()
                        .spawn(async move {
                            let res = rasterize_official_svg(&svg_bytes);
                            if res.is_ok() {
                                write_disk_svg_with_prune(job_key, &svg_bytes, prune);
                            }
                            res
                        })
                        .await;
                    match rasterized {
                        Ok(diagram) => OfficialEntry::Ready(diagram),
                        Err(err) => OfficialEntry::Failed(err),
                    }
                }
                Err(err) => OfficialEntry::Failed(err),
            };

            ENGINE.with(|s| {
                let mut s = s.borrow_mut();
                s.drawing.clear();
                s.insert(job.key, entry);
            });
            image_cache::notify_ui_refresh();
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
                webview2_root_dir().join(format!("mermaid-driver-{}.html", std::process::id()));
            let page_for_write = page_path.clone();
            // 解压与 3.5MB HTML 落盘一并放在后台线程，彻底避免首次遇到公式/图表时阻塞滚动帧
            cx.background_executor()
                .spawn(async move {
                    let html = super::build_mermaid_driver_html()?;
                    std::fs::write(&page_for_write, html).map_err(|e| e.to_string())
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
                None => Err("Mermaid driver page did not signal ready".to_string()),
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

