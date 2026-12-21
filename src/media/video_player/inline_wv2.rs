//! Windows 嵌入式 WebView2 行内 HTML5 视频播放器。

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{App, AsyncApp, Window};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_COLOR, COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW, ICoreWebView2,
    ICoreWebView2_3, ICoreWebView2Controller, ICoreWebView2Controller2,
};
use webview2_com::{ExecuteScriptCompletedHandler, WebMessageReceivedEventHandler};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, MoveWindow, SW_HIDE, SW_SHOWNA, ShowWindow, WS_CHILD,
    WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};

use super::{
    DiskVideoMeta, InlineVideoLayout, MetaEntry, VideoMeta, cache_key, disk_cache_paths,
    file_mtime_tag, meta_store, percent_encode_component,
};
use crate::export::printing::wv2::{create_webview2_with_args, webview2_root_dir};
use crate::markdown::highlight::{DARK_CODE_BG, LIGHT_CODE_BG};
use crate::media::image_cache::{self, is_remote_uri, normalize_uri, resolve_local_image_path};
use crate::platform;

const PLAYER_HOST: &str = "player.plume.local";
const VIDEO_HOST: &str = "video.plume.local";
const INIT_TIMEOUT: Duration = Duration::from_secs(15);
/// 允许免用户手势直接有声自动播放，点击 GPUI 卡片一次即可立即开播，无需在 WebView2 内二次点击。
const AUTOPLAY_BROWSER_ARGS: &str = "--autoplay-policy=no-user-gesture-required";
/// 离屏预渲染坐标：子窗口位于父窗口客户区外被 Windows 自动裁掉，但 `SetIsVisible(true)` 保持 GPU 解码全速运行。
const OFFSCREEN_POS: i32 = -20_000;

/// HTML5 内嵌播放器模板：
/// - 外层 `html, body` 使用与 GPUI 卡片完全一致的底色（`LIGHT_CODE_BG` / `DARK_CODE_BG`），
///   由 Chromium GPU 抗锯齿绘制 8px 圆角框与 1px 细边，杜绝 1-bit 锯齿 GDI 裁剪。
/// - `#mount` 施加 `clip-path: inset(0 round ...)`，确保硬件解码 `<video>` 层四角同样平滑抗锯齿裁切。
/// - 首帧解码并完成两次 rAF 合成后再回传 `frame_ready`，宿主页在此之前将子窗口保持离屏，实现封面→正片无缝零闪烁切换。
/// - 响应全局 `reduce_motion` 标志控制页内过渡动效。
const VIDEO_PLAYER_HTML: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8" />
<style>
  * { box-sizing: border-box; }
  :root {
    --outer-bg: #2d2a2e;
    --stage-bg: #141518;
    --frame-bd: rgba(255, 255, 255, 0.09);
    --fg: #e4e6eb;
    --err-bg: rgba(20, 22, 28, 0.92);
    --err-bd: rgba(255, 255, 255, 0.14);
    --r-tl: 8px;
    --r-tr: 8px;
    --r-br: 8px;
    --r-bl: 8px;
    --ir-tl: 7px;
    --ir-tr: 7px;
    --ir-br: 7px;
    --ir-bl: 7px;
    --bw-t: 1px;
    --bw-r: 1px;
    --bw-b: 1px;
    --bw-l: 1px;
    color-scheme: dark;
  }
  :root[data-theme="light"] {
    --outer-bg: #faf6f4;
    --frame-bd: rgba(15, 23, 42, 0.10);
  }
  :root[data-theme="dark"] {
    --outer-bg: #2d2a2e;
    --frame-bd: rgba(255, 255, 255, 0.09);
  }
  :root[data-audio="1"][data-theme="light"] {
    --stage-bg: #ffffff;
    --frame-bd: #ededf0;
    --fg: #18181b;
    --err-bg: #f4f4f5;
    --err-bd: #e4e4e7;
    color-scheme: light;
  }
  :root[data-audio="1"][data-theme="dark"] {
    --stage-bg: #191a1e;
    --frame-bd: rgba(255, 255, 255, 0.07);
    --fg: #e4e6eb;
    --err-bg: rgba(34, 36, 40, 0.96);
    --err-bd: rgba(255, 255, 255, 0.12);
    color-scheme: dark;
  }
  html, body {
    margin: 0;
    padding: 0;
    width: 100%;
    height: 100%;
    background: var(--outer-bg);
    overflow: hidden;
    font-family: "Microsoft YaHei UI", sans-serif;
    color: var(--fg);
  }
  #frame {
    position: relative;
    width: 100%;
    height: 100%;
    background: var(--stage-bg);
    border-style: solid;
    border-color: var(--frame-bd);
    border-top-width: var(--bw-t);
    border-right-width: var(--bw-r);
    border-bottom-width: var(--bw-b);
    border-left-width: var(--bw-l);
    border-top-left-radius: var(--r-tl);
    border-top-right-radius: var(--r-tr);
    border-bottom-right-radius: var(--r-br);
    border-bottom-left-radius: var(--r-bl);
    overflow: hidden;
    isolation: isolate;
  }
  #mount {
    width: 100%;
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
    border-top-left-radius: var(--ir-tl);
    border-top-right-radius: var(--ir-tr);
    border-bottom-right-radius: var(--ir-br);
    border-bottom-left-radius: var(--ir-bl);
    clip-path: inset(0 round var(--ir-tl) var(--ir-tr) var(--ir-br) var(--ir-bl));
    opacity: 1;
  }
  :root[data-audio="1"][data-reduce-motion="0"] #mount.entering {
    opacity: 0;
    transform: translateY(3px);
  }
  :root[data-audio="1"][data-reduce-motion="0"] #mount {
    transition: opacity 180ms cubic-bezier(0.22, 1, 0.36, 1), transform 200ms cubic-bezier(0.22, 1, 0.36, 1);
  }
  :root[data-reduce-motion="1"] #mount {
    transition: none;
    transform: none;
    opacity: 1;
  }
  video {
    width: 100%;
    height: 100%;
    display: block;
    object-fit: contain;
    background: var(--stage-bg);
    outline: none;
  }
  audio {
    width: calc(100% - 20px);
    max-width: 100%;
    outline: none;
  }
  #err {
    display: none;
    position: absolute;
    left: 50%;
    top: 50%;
    transform: translate(-50%, -50%);
    padding: 10px 16px;
    border-radius: 8px;
    background: var(--err-bg);
    border: 1px solid var(--err-bd);
    font-size: 12.5px;
    text-align: center;
    max-width: calc(100% - 24px);
  }
</style>
</head>
<body>
  <div id="frame">
    <div id="mount"></div>
    <div id="err"></div>
  </div>
  <script>
const root = document.documentElement;
const mount = document.getElementById('mount');
const err = document.getElementById('err');
let activeSeq = 0;
let fallbackTimer = 0;

function postMsg(obj) {
  if (window.chrome && window.chrome.webview) {
    try {
      window.chrome.webview.postMessage(JSON.stringify(obj));
    } catch (_) {}
  }
}

function applyStyle(dark, isAudio, clipMask, reduceMotion) {
  root.dataset.theme = dark ? 'dark' : 'light';
  root.dataset.audio = isAudio ? '1' : '0';
  root.dataset.reduceMotion = reduceMotion ? '1' : '0';
  const cTop = (clipMask & 1) !== 0;
  const cRight = (clipMask & 2) !== 0;
  const cBottom = (clipMask & 4) !== 0;
  const cLeft = (clipMask & 8) !== 0;
  const rTL = (!cTop && !cLeft) ? 8 : 0;
  const rTR = (!cTop && !cRight) ? 8 : 0;
  const rBR = (!cBottom && !cRight) ? 8 : 0;
  const rBL = (!cBottom && !cLeft) ? 8 : 0;
  root.style.setProperty('--r-tl', rTL + 'px');
  root.style.setProperty('--r-tr', rTR + 'px');
  root.style.setProperty('--r-br', rBR + 'px');
  root.style.setProperty('--r-bl', rBL + 'px');
  root.style.setProperty('--ir-tl', Math.max(0, rTL - 1) + 'px');
  root.style.setProperty('--ir-tr', Math.max(0, rTR - 1) + 'px');
  root.style.setProperty('--ir-br', Math.max(0, rBR - 1) + 'px');
  root.style.setProperty('--ir-bl', Math.max(0, rBL - 1) + 'px');
  root.style.setProperty('--bw-t', cTop ? '0px' : '1px');
  root.style.setProperty('--bw-r', cRight ? '0px' : '1px');
  root.style.setProperty('--bw-b', cBottom ? '0px' : '1px');
  root.style.setProperty('--bw-l', cLeft ? '0px' : '1px');
}

function teardownMedia() {
  activeSeq += 1;
  if (fallbackTimer) {
    clearTimeout(fallbackTimer);
    fallbackTimer = 0;
  }
  const prev = document.getElementById('v');
  if (prev) {
    try {
      prev.pause();
      prev.removeAttribute('src');
      prev.load();
    } catch (_) {}
    prev.remove();
  }
  mount.classList.remove('entering');
  err.style.display = 'none';
  err.textContent = '';
}

function loadMedia(src, key, dark, isAudio, clipMask, reduceMotion, seq) {
  teardownMedia();
  const loadSeq = seq || activeSeq;
  activeSeq = loadSeq;
  applyStyle(dark, isAudio, clipMask, reduceMotion);

  if (isAudio && !reduceMotion) {
    mount.classList.add('entering');
  } else {
    mount.classList.remove('entering');
  }

  const v = document.createElement(isAudio ? 'audio' : 'video');
  v.id = 'v';
  v.controls = true;
  v.autoplay = true;
  v.preload = 'auto';
  if (!isAudio) {
    v.playsInline = true;
  }
  mount.appendChild(v);

  let metaSent = false;
  let readySent = false;

  function postMeta() {
    if (loadSeq !== activeSeq || metaSent) return;
    metaSent = true;
    postMsg({
      type: 'meta',
      key,
      duration: isFinite(v.duration) ? v.duration : null,
      width: !isAudio && v.videoWidth ? v.videoWidth : null,
      height: !isAudio && v.videoHeight ? v.videoHeight : null,
    });
  }

  function signalReady(immediate) {
    if (loadSeq !== activeSeq || readySent) return;
    readySent = true;
    if (fallbackTimer) {
      clearTimeout(fallbackTimer);
      fallbackTimer = 0;
    }
    let fired = false;
    const commit = () => {
      if (fired || loadSeq !== activeSeq) return;
      fired = true;
      postMsg({ type: 'frame_ready', seq: loadSeq, key });
      if (isAudio && !reduceMotion) {
        requestAnimationFrame(() => {
          if (loadSeq === activeSeq) mount.classList.remove('entering');
        });
      }
    };
    if (immediate) {
      commit();
    } else {
      // 等待两帧 rAF 确保首帧已真正合成到 DirectComposition 表面，再辅以 80ms 兜底防偶发节流
      const guard = setTimeout(commit, 80);
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          clearTimeout(guard);
          commit();
        });
      });
    }
  }

  function tryPlay() {
    if (loadSeq !== activeSeq) return;
    try {
      const p = v.play();
      if (p && typeof p.catch === 'function') {
        p.catch(() => {});
      }
    } catch (_) {}
  }

  v.addEventListener('loadedmetadata', () => {
    postMeta();
    if (isAudio) {
      tryPlay();
      signalReady(false);
    }
  });
  v.addEventListener('loadeddata', () => {
    if (v.paused && !v.ended) tryPlay();
    signalReady(false);
  });
  v.addEventListener('canplay', () => {
    if (v.paused && !v.ended) tryPlay();
    signalReady(false);
  });
  v.addEventListener('playing', () => {
    signalReady(false);
  });
  v.addEventListener('error', () => {
    if (loadSeq !== activeSeq) return;
    err.textContent = isAudio
      ? '无法解码当前音频格式，可点击右上角在系统播放器中打开'
      : '无法解码当前视频格式，可点击右上角在系统播放器中打开';
    err.style.display = 'block';
    mount.classList.remove('entering');
    signalReady(true);
  });

  if (src) {
    v.src = src;
    tryPlay();
    // 远程慢速流 1.5s 兜底显形，避免用户误以为无响应
    fallbackTimer = setTimeout(() => signalReady(true), 1500);
  } else {
    if (key) {
      err.textContent = isAudio
        ? '找不到本地音频文件，请检查路径是否存在'
        : '找不到本地视频文件，请检查路径是否存在';
      err.style.display = 'block';
      mount.classList.remove('entering');
    }
    signalReady(true);
  }
}

window.__plumeApplyStyle = applyStyle;
window.__plumeLoad = loadMedia;
window.__plumeClear = teardownMedia;

const params = new URLSearchParams(location.search);
loadMedia(
  params.get('src') || '',
  params.get('key') || '',
  params.get('theme') !== 'light',
  params.get('audio') === '1',
  parseInt(params.get('clip') || '0', 10) || 0,
  params.get('rm') === '1',
  parseInt(params.get('seq') || '1', 10) || 1
);
postMsg({ type: 'ready' });
  </script>
</body>
</html>
"#;

struct ActivePlayer {
    parent_hwnd: HWND,
    child_hwnd: HWND,
    controller: ICoreWebView2Controller,
    web: ICoreWebView2,
    current_key: String,
    current_audio: bool,
    current_dark: bool,
    current_clip_edges: u8,
    current_reduce_motion: bool,
    current_seq: u64,
    last_rect: (i32, i32, i32, i32),
    last_size: (i32, i32),
    onscreen: bool,
    controller_visible: bool,
}

impl Drop for ActivePlayer {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
            let _ = DestroyWindow(self.child_hwnd);
        }
    }
}

#[derive(Default)]
struct PlayerRuntime {
    opening: bool,
    page_ready: bool,
    active_load_seq: u64,
    frame_ready_seq: u64,
    player: Option<ActivePlayer>,
    desired: Option<DesiredVideo>,
}

#[derive(Clone)]
struct DesiredVideo {
    key: String,
    raw_src: String,
    base_dir: Option<PathBuf>,
    layout: InlineVideoLayout,
    parent_hwnd: HWND,
}

thread_local! {
    static RUNTIME: RefCell<PlayerRuntime> = RefCell::default();
}

fn outer_bg_color(dark: bool) -> COREWEBVIEW2_COLOR {
    let hex = if dark { DARK_CODE_BG } else { LIGHT_CODE_BG };
    COREWEBVIEW2_COLOR {
        A: 255,
        R: ((hex >> 16) & 0xff) as u8,
        G: ((hex >> 8) & 0xff) as u8,
        B: (hex & 0xff) as u8,
    }
}

fn set_controller_bg(controller: &ICoreWebView2Controller, dark: bool) {
    if let Ok(ctl2) = controller.cast::<ICoreWebView2Controller2>() {
        unsafe {
            let _ = ctl2.SetDefaultBackgroundColor(outer_bg_color(dark));
        }
    }
}

fn ensure_player_html_dir() -> Result<PathBuf, String> {
    let dir = webview2_root_dir();
    let html_path = dir.join("video-player.html");
    let _ = std::fs::write(&html_path, VIDEO_PLAYER_HTML);
    Ok(dir)
}

fn navigate_player(player: &mut ActivePlayer, desired: &DesiredVideo, page_ready: bool, seq: u64) {
    set_controller_bg(&player.controller, desired.layout.dark);
    let norm = normalize_uri(&desired.raw_src);
    let video_url = if is_remote_uri(&norm) {
        norm
    } else if let Some(local) = resolve_local_image_path(&norm, desired.base_dir.as_deref()) {
        let Some(parent) = local.parent() else {
            return;
        };
        let Some(fname) = local.file_name().and_then(|s| s.to_str()) else {
            return;
        };
        if let Ok(web3) = player.web.cast::<ICoreWebView2_3>() {
            unsafe {
                let _ = web3.SetVirtualHostNameToFolderMapping(
                    &HSTRING::from(VIDEO_HOST),
                    &HSTRING::from(parent.as_os_str()),
                    COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
                );
            }
        }
        format!(
            "https://{VIDEO_HOST}/{}?v={seq}",
            percent_encode_component(fname)
        )
    } else {
        // 本地视频路径解析失败时传空源：前端清空旧画面、显示错误提示并回传 frame_ready，避免加载状态永久卡死
        String::new()
    };

    if page_ready {
        let src_js = serde_json::to_string(&video_url).unwrap_or_else(|_| "\"\"".to_string());
        let key_js = serde_json::to_string(&desired.key).unwrap_or_else(|_| "\"\"".to_string());
        let script = format!(
            "if(window.__plumeLoad){{window.__plumeLoad({src_js},{key_js},{},{},{},{},{seq});}}",
            desired.layout.dark,
            desired.layout.audio_only,
            desired.layout.clip_edges,
            desired.layout.reduce_motion
        );
        unsafe {
            let _ = player.web.ExecuteScript(
                &HSTRING::from(script),
                &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))),
            );
        }
    } else {
        let page_url = format!(
            "https://{PLAYER_HOST}/video-player.html?src={}&key={}&audio={}&theme={}&clip={}&rm={}&seq={seq}",
            percent_encode_component(&video_url),
            percent_encode_component(&desired.key),
            if desired.layout.audio_only { "1" } else { "0" },
            if desired.layout.dark { "dark" } else { "light" },
            desired.layout.clip_edges,
            if desired.layout.reduce_motion { "1" } else { "0" },
        );
        unsafe {
            let _ = player.web.Navigate(&HSTRING::from(page_url));
        }
    }
    player.current_key = desired.key.clone();
    player.current_audio = desired.layout.audio_only;
    player.current_dark = desired.layout.dark;
    player.current_clip_edges = desired.layout.clip_edges;
    player.current_reduce_motion = desired.layout.reduce_motion;
    player.current_seq = seq;
}

fn sync_player_style(player: &mut ActivePlayer, layout: InlineVideoLayout) {
    if player.current_dark == layout.dark
        && player.current_audio == layout.audio_only
        && player.current_clip_edges == layout.clip_edges
        && player.current_reduce_motion == layout.reduce_motion
    {
        return;
    }
    if player.current_dark != layout.dark {
        set_controller_bg(&player.controller, layout.dark);
    }
    player.current_dark = layout.dark;
    player.current_audio = layout.audio_only;
    player.current_clip_edges = layout.clip_edges;
    player.current_reduce_motion = layout.reduce_motion;
    let script = format!(
        "if(window.__plumeApplyStyle){{window.__plumeApplyStyle({},{},{},{});}}",
        layout.dark, layout.audio_only, layout.clip_edges, layout.reduce_motion
    );
    unsafe {
        let _ = player.web.ExecuteScript(
            &HSTRING::from(script),
            &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))),
        );
    }
}

/// 统一驱动子窗口呈现态：
/// - `visible && ready`：定位到目标屏幕矩形并显示；
/// - `visible && !ready`：离屏保持 `SetIsVisible(true)` 与目标尺寸，让 Chromium 全速解码首帧且不闪烁露底；
/// - `!visible`：隐藏子窗口并暂停可见性。
fn apply_presentation(
    player: &mut ActivePlayer,
    rect: (i32, i32, i32, i32),
    visible: bool,
    ready: bool,
) {
    let (x, y, w, h) = rect;
    let can_run = visible && w >= 40 && h >= 40;
    if can_run && ready {
        if !player.onscreen || player.last_rect != rect {
            unsafe {
                let _ = MoveWindow(player.child_hwnd, x, y, w, h, true);
                if player.last_size != (w, h) {
                    let _ = player.controller.SetBounds(RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    });
                }
            }
            player.last_rect = rect;
            player.last_size = (w, h);
            player.onscreen = true;
        }
        if !player.controller_visible {
            unsafe {
                let _ = ShowWindow(player.child_hwnd, SW_SHOWNA);
                let _ = player.controller.SetIsVisible(true);
            }
            player.controller_visible = true;
        }
    } else if can_run {
        // 首帧尚未就绪：保持离屏尺寸一致与 IsVisible(true)，避免白屏/黑屏闪烁同时不节流视频解码
        if player.onscreen || player.last_size != (w, h) || !player.controller_visible {
            unsafe {
                let _ = MoveWindow(player.child_hwnd, OFFSCREEN_POS, OFFSCREEN_POS, w, h, false);
                if player.last_size != (w, h) {
                    let _ = player.controller.SetBounds(RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    });
                }
            }
            player.last_rect = rect;
            player.last_size = (w, h);
            player.onscreen = false;
        }
        if !player.controller_visible {
            unsafe {
                let _ = ShowWindow(player.child_hwnd, SW_SHOWNA);
                let _ = player.controller.SetIsVisible(true);
            }
            player.controller_visible = true;
        }
    } else if player.controller_visible || player.onscreen {
        unsafe {
            let _ = player.controller.SetIsVisible(false);
            let _ = ShowWindow(player.child_hwnd, SW_HIDE);
        }
        player.controller_visible = false;
        player.onscreen = false;
    }
}

pub fn is_ready_for(raw_src: &str, base_dir: Option<&std::path::Path>) -> bool {
    let key = cache_key(raw_src, base_dir);
    if key.is_empty() {
        return false;
    }
    RUNTIME.with(|rt| {
        let rt = rt.borrow();
        rt.active_load_seq > 0
            && rt.frame_ready_seq == rt.active_load_seq
            && rt.desired.as_ref().is_some_and(|d| d.key == key)
    })
}

pub fn open_or_sync(
    raw_src: String,
    base_dir: Option<PathBuf>,
    layout: InlineVideoLayout,
    window: &Window,
    cx: &mut App,
) {
    let Some(parent_hwnd) = platform::window_hwnd(window) else {
        return;
    };
    let key = cache_key(&raw_src, base_dir.as_deref());
    let desired = DesiredVideo {
        key: key.clone(),
        raw_src,
        base_dir,
        layout,
        parent_hwnd,
    };

    // 绝不在持有 RefCell 借用期间调用跨进程 COM / Win32 API（STA 消息泵可能重入 WebMessageReceived 触发 BorrowMutError）。
    let (existing_player, stale_player, need_spawn, page_ready, next_seq, frame_ready_seq) =
        RUNTIME.with(|rt| {
            let mut rt = rt.borrow_mut();
            rt.desired = Some(desired.clone());
            let ready = rt.page_ready;
            if let Some(player) = rt.player.take() {
                if player.parent_hwnd == parent_hwnd {
                    let switching = player.current_key != desired.key
                        || player.current_audio != desired.layout.audio_only
                        || player.current_seq == 0;
                    let seq = if switching {
                        rt.active_load_seq = rt.active_load_seq.wrapping_add(1).max(1);
                        rt.frame_ready_seq = 0;
                        rt.active_load_seq
                    } else {
                        player.current_seq
                    };
                    let ready_seq = rt.frame_ready_seq;
                    return (Some(player), None, false, ready, seq, ready_seq);
                }
                rt.page_ready = false;
                rt.frame_ready_seq = 0;
                if rt.opening {
                    return (None, Some(player), false, false, 0, 0);
                }
                rt.opening = true;
                return (None, Some(player), true, false, 0, 0);
            }
            if rt.opening {
                return (None, None, false, false, 0, 0);
            }
            rt.page_ready = false;
            rt.frame_ready_seq = 0;
            rt.opening = true;
            (None, None, true, false, 0, 0)
        });

    drop(stale_player);

    if let Some(mut player) = existing_player {
        let switching = player.current_key != desired.key
            || player.current_audio != desired.layout.audio_only
            || player.current_seq == 0;
        let ready = if switching {
            // 先离屏再切源，确保旧媒体帧不出现在新卡片位置
            apply_presentation(&mut player, desired.layout.rect, desired.layout.visible, false);
            navigate_player(&mut player, &desired, page_ready, next_seq);
            false
        } else {
            sync_player_style(&mut player, desired.layout);
            frame_ready_seq == player.current_seq && player.current_seq > 0
        };
        apply_presentation(&mut player, desired.layout.rect, desired.layout.visible, ready);
        // 归还播放器前确认期间未被 close()/pause_and_hide() 清空；同时补偿在 COM 调用期间到达的 frame_ready。
        let late_reveal = RUNTIME.with(|rt| {
            let mut rt = rt.borrow_mut();
            if rt.desired.is_some() && rt.player.is_none() {
                let became_ready =
                    rt.frame_ready_seq == player.current_seq && player.current_seq > 0 && !player.onscreen;
                if became_ready {
                    let latest = rt.desired.clone();
                    return (Some(player), latest, false);
                }
                rt.player = Some(player);
                (None, None, false)
            } else {
                (Some(player), None, true)
            }
        });
        match late_reveal {
            (Some(mut p), Some(latest), false) => {
                apply_presentation(&mut p, latest.layout.rect, latest.layout.visible, true);
                let discard = RUNTIME.with(|rt| {
                    let mut rt = rt.borrow_mut();
                    if rt.desired.is_some() && rt.player.is_none() {
                        rt.player = Some(p);
                        None
                    } else {
                        Some(p)
                    }
                });
                drop(discard);
            }
            (Some(p), _, true) => drop(p),
            _ => {}
        }
        return;
    }

    if need_spawn {
        cx.spawn(async move |cx| {
            let _ = init_player(parent_hwnd, cx).await;
        })
        .detach();
    }
}

pub fn hide() {
    let player = RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        if let Some(d) = rt.desired.as_mut() {
            d.layout.visible = false;
        }
        rt.player.take()
    });
    if let Some(mut player) = player {
        let rect = player.last_rect;
        apply_presentation(&mut player, rect, false, false);
        let drop_it = RUNTIME.with(|rt| {
            let mut rt = rt.borrow_mut();
            if rt.player.is_none() && rt.desired.is_some() {
                rt.player = Some(player);
                None
            } else {
                Some(player)
            }
        });
        drop(drop_it);
    }
}

/// 停止播放并清空媒体源，但保留已就绪的 WebView2 控制器在内存中，下次点播无需冷启动。
pub fn pause_and_hide() {
    let player = RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        rt.desired = None;
        rt.active_load_seq = rt.active_load_seq.wrapping_add(1).max(1);
        rt.frame_ready_seq = 0;
        rt.player.take()
    });
    if let Some(mut player) = player {
        unsafe {
            let _ = player.web.ExecuteScript(
                &HSTRING::from("if(window.__plumeClear){window.__plumeClear();}"),
                &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))),
            );
        }
        let rect = player.last_rect;
        apply_presentation(&mut player, rect, false, false);
        player.current_key.clear();
        player.current_seq = 0;
        let discard = RUNTIME.with(|rt| {
            let mut rt = rt.borrow_mut();
            if rt.player.is_none() {
                rt.player = Some(player);
                None
            } else {
                Some(player)
            }
        });
        drop(discard);
    }
}

pub fn close() {
    // 先移出 player 并释放 RefCell 借用，再执行 COM ExecuteScript / Close / DestroyWindow
    let player = RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        rt.desired = None;
        rt.page_ready = false;
        rt.active_load_seq = rt.active_load_seq.wrapping_add(1).max(1);
        rt.frame_ready_seq = 0;
        rt.player.take()
    });
    if let Some(player) = player {
        unsafe {
            let _ = player.web.ExecuteScript(
                &HSTRING::from("if(window.__plumeClear){window.__plumeClear();}"),
                &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))),
            );
        }
        drop(player);
    }
}

async fn init_player(parent_hwnd: HWND, cx: &mut AsyncApp) -> Result<(), String> {
    let finish_err = |msg: String| {
        RUNTIME.with(|rt| {
            let mut rt = rt.borrow_mut();
            rt.opening = false;
            rt.page_ready = false;
            rt.frame_ready_seq = 0;
        });
        Err(msg)
    };
    let html_dir = match ensure_player_html_dir() {
        Ok(d) => d,
        Err(e) => return finish_err(e),
    };
    // 独立 profile 目录承载 `--autoplay-policy=no-user-gesture-required`，避免与 PDF/Mermaid 共享环境参数冲突
    let profile_dir = html_dir.join("video-profile");
    let _ = std::fs::create_dir_all(&profile_dir);

    let child_hwnd = match unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            PCWSTR::null(),
            WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            OFFSCREEN_POS,
            OFFSCREEN_POS,
            16,
            16,
            Some(parent_hwnd),
            None,
            None,
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => return finish_err(e.to_string()),
    };

    let (_env, controller, web) = match create_webview2_with_args(
        child_hwnd,
        &profile_dir,
        Some(AUTOPLAY_BROWSER_ARGS),
        INIT_TIMEOUT,
        cx,
    )
    .await
    {
        Ok(res) => res,
        Err(e) => {
            unsafe {
                let _ = DestroyWindow(child_hwnd);
            }
            return finish_err(format!("{e:?}"));
        }
    };

    if let Ok(web3) = web.cast::<ICoreWebView2_3>() {
        unsafe {
            let _ = web3.SetVirtualHostNameToFolderMapping(
                &HSTRING::from(PLAYER_HOST),
                &HSTRING::from(html_dir.as_os_str()),
                COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
            );
        }
    }

    // 接收播放器页面就绪、首帧解码完成（触发无缝上屏）与媒体元信息回传
    let mut token = 0i64;
    unsafe {
        let _ = web.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(|_, args| {
                if let Some(a) = args {
                    let mut raw = PWSTR::null();
                    if a.TryGetWebMessageAsString(&mut raw).is_ok() {
                        let text = webview2_com::take_pwstr(raw);
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                            let msg_type = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
                            if msg_type == "ready" {
                                RUNTIME.with(|rt| rt.borrow_mut().page_ready = true);
                                return Ok(());
                            }
                            if msg_type == "frame_ready" {
                                let seq = v.get("seq").and_then(|x| x.as_u64()).unwrap_or(0);
                                let reveal = RUNTIME.with(|rt| {
                                    let mut rt = rt.borrow_mut();
                                    if seq == 0 || seq != rt.active_load_seq {
                                        return None;
                                    }
                                    rt.frame_ready_seq = seq;
                                    Some((rt.player.take(), rt.desired.clone()))
                                });
                                if let Some((Some(mut player), Some(desired))) = reveal {
                                    apply_presentation(
                                        &mut player,
                                        desired.layout.rect,
                                        desired.layout.visible,
                                        true,
                                    );
                                    let discard = RUNTIME.with(|rt| {
                                        let mut rt = rt.borrow_mut();
                                        if rt.player.is_none() {
                                            rt.player = Some(player);
                                            None
                                        } else {
                                            Some(player)
                                        }
                                    });
                                    drop(discard);
                                    image_cache::notify_ui_refresh();
                                } else if reveal.is_some() {
                                    image_cache::notify_ui_refresh();
                                }
                                return Ok(());
                            }
                            let msg_key = v
                                .get("key")
                                .and_then(|x| x.as_str())
                                .map(str::to_string);
                            let duration = v
                                .get("duration")
                                .and_then(|x| x.as_f64())
                                .map(|x| x as f32);
                            let width = v
                                .get("width")
                                .and_then(|x| x.as_u64())
                                .map(|x| x as u32);
                            let height = v
                                .get("height")
                                .and_then(|x| x.as_u64())
                                .map(|x| x as u32);
                            let desired_snap = RUNTIME.with(|rt| rt.borrow().desired.clone());
                            if let Some(desired) = desired_snap {
                                // 仅当消息携带的 key 与当前目标一致时才落盘/更新，杜绝切视频时旧回调串写新视频元数据
                                if msg_key.as_deref().is_some_and(|k| !k.is_empty() && k != desired.key) {
                                    return Ok(());
                                }
                                let key = desired.key.clone();
                                if let Ok(mut map) = meta_store().lock() {
                                    let (existing_poster, old_dur, old_w, old_h) = match map.get(&key) {
                                        Some(MetaEntry::Ready(m)) => (m.poster.clone(), m.duration_secs, m.width, m.height),
                                        _ => (None, None, None, None),
                                    };
                                    let meta = VideoMeta {
                                        poster: existing_poster,
                                        duration_secs: duration.or(old_dur),
                                        width: width.or(old_w),
                                        height: height.or(old_h),
                                    };
                                    map.insert(key.clone(), MetaEntry::Ready(Arc::new(meta)));
                                }
                                image_cache::notify_ui_refresh();
                                // 磁盘路径解析、mtime 查询与元数据落盘移到后台线程，避免阻塞 WebView2 COM/UI 线程
                                let raw_src = desired.raw_src;
                                let base_dir = desired.base_dir;
                                let _ = std::thread::Builder::new()
                                    .name("plume-video-meta-save".into())
                                    .spawn(move || {
                                        let local = resolve_local_image_path(
                                            &normalize_uri(&raw_src),
                                            base_dir.as_deref(),
                                        );
                                        if let Some((json_path, _)) = disk_cache_paths(
                                            &key,
                                            local.as_deref().map_or(0, file_mtime_tag),
                                        ) {
                                            let disk = DiskVideoMeta {
                                                duration_secs: duration,
                                                width,
                                                height,
                                            };
                                            if let Ok(s) = serde_json::to_string(&disk) {
                                                let _ = std::fs::write(json_path, s);
                                            }
                                        }
                                    });
                            }
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        );
    }

    let mut player = ActivePlayer {
        parent_hwnd,
        child_hwnd,
        controller,
        web,
        current_key: String::new(),
        current_audio: false,
        current_dark: true,
        current_clip_edges: 0,
        current_reduce_motion: false,
        current_seq: 0,
        last_rect: (0, 0, 0, 0),
        last_size: (0, 0),
        onscreen: false,
        controller_visible: false,
    };

    let (desired_opt, seq) = RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        rt.opening = false;
        let d = rt.desired.clone();
        let seq = if d.as_ref().is_some_and(|x| x.parent_hwnd == parent_hwnd) {
            rt.active_load_seq = rt.active_load_seq.wrapping_add(1).max(1);
            rt.frame_ready_seq = 0;
            rt.active_load_seq
        } else {
            0
        };
        (d, seq)
    });
    // 若初始化期间调用方已 close()/pause_and_hide()（desired == None）或切换了父窗口，立即在锁外销毁避免泄漏。
    let Some(desired) = desired_opt.filter(|d| d.parent_hwnd == parent_hwnd) else {
        drop(player);
        return Ok(());
    };
    // 先按目标尺寸在离屏就位（SetIsVisible(true)），再导航加载；等 JS 回传 frame_ready 后立刻无缝上屏。
    apply_presentation(&mut player, desired.layout.rect, desired.layout.visible, false);
    navigate_player(&mut player, &desired, false, seq);
    let late = RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        if rt.desired.as_ref().is_some_and(|d| d.parent_hwnd == parent_hwnd) {
            let became_ready = rt.frame_ready_seq == seq && seq > 0;
            if became_ready {
                return (Some(player), rt.desired.clone(), false);
            }
            rt.player = Some(player);
            (None, None, false)
        } else {
            (Some(player), None, true)
        }
    });
    match late {
        (Some(mut p), Some(latest), false) => {
            apply_presentation(&mut p, latest.layout.rect, latest.layout.visible, true);
            let discard = RUNTIME.with(|rt| {
                let mut rt = rt.borrow_mut();
                if rt.player.is_none() {
                    rt.player = Some(p);
                    None
                } else {
                    Some(p)
                }
            });
            drop(discard);
        }
        (Some(p), _, true) => drop(p),
        _ => {}
    }
    cx.update(|cx| cx.refresh_windows());
    Ok(())
}
