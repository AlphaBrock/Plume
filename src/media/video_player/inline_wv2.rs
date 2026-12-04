//! Windows 嵌入式 WebView2 行内 HTML5 视频播放器。

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{App, AsyncApp, Window};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW, ICoreWebView2, ICoreWebView2_3,
    ICoreWebView2Controller,
};
use webview2_com::{ExecuteScriptCompletedHandler, WebMessageReceivedEventHandler};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, MoveWindow, SW_HIDE, SW_SHOWNA, ShowWindow, WS_CHILD,
    WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR, w};

use super::{DiskVideoMeta, MetaEntry, VideoMeta, cache_key, disk_cache_paths, file_mtime_tag, meta_store, percent_encode_component};
use crate::media::image_cache::{self, is_remote_uri, normalize_uri, resolve_local_image_path};
use crate::platform;
use crate::export::printing::wv2::{create_webview2, webview2_root_dir};

const PLAYER_HOST: &str = "player.plume.local";
const VIDEO_HOST: &str = "video.plume.local";
const INIT_TIMEOUT: Duration = Duration::from_secs(15);

const VIDEO_PLAYER_HTML: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8" />
<style>
  html, body {
margin: 0;
padding: 0;
width: 100%;
height: 100%;
background: #0b0c10;
overflow: hidden;
display: flex;
align-items: center;
justify-content: center;
font-family: "Microsoft YaHei UI", sans-serif;
color: #e4e6eb;
  }
  video {
width: 100%;
height: 100%;
object-fit: contain;
background: #0b0c10;
outline: none;
  }
  #err {
display: none;
position: absolute;
padding: 12px 18px;
border-radius: 10px;
background: rgba(20, 22, 28, 0.9);
border: 1px solid rgba(255, 255, 255, 0.14);
font-size: 13px;
text-align: center;
  }
</style>
</head>
<body>
  <video id="v" controls autoplay playsinline preload="auto"></video>
  <div id="err"></div>
  <script>
const params = new URLSearchParams(location.search);
const src = params.get('src') || '';
const v = document.getElementById('v');
const err = document.getElementById('err');
let reported = false;
function postMeta() {
  if (reported || !window.chrome || !window.chrome.webview) return;
  reported = true;
  const msg = {
    duration: isFinite(v.duration) ? v.duration : null,
    width: v.videoWidth || null,
    height: v.videoHeight || null,
  };
  try {
    window.chrome.webview.postMessage(JSON.stringify(msg));
  } catch (_) {}
}
v.addEventListener('loadedmetadata', postMeta);
v.addEventListener('error', () => {
  err.textContent = '无法解码当前视频格式，可点击右上角在系统播放器中打开';
  err.style.display = 'block';
});
if (src) {
  v.src = src;
  v.play().catch(() => {});
}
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
    last_rect: (i32, i32, i32, i32),
    visible: bool,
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
    player: Option<ActivePlayer>,
    desired: Option<DesiredVideo>,
}

#[derive(Clone)]
struct DesiredVideo {
    key: String,
    raw_src: String,
    base_dir: Option<PathBuf>,
    rect: (i32, i32, i32, i32),
    visible: bool,
    parent_hwnd: HWND,
}

thread_local! {
    static RUNTIME: RefCell<PlayerRuntime> = RefCell::default();
}

fn ensure_player_html_dir() -> Result<PathBuf, String> {
    let dir = webview2_root_dir();
    let html_path = dir.join("video-player.html");
    let _ = std::fs::write(&html_path, VIDEO_PLAYER_HTML);
    Ok(dir)
}

fn navigate_player(player: &mut ActivePlayer, desired: &DesiredVideo) {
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
        format!("https://{VIDEO_HOST}/{}", percent_encode_component(fname))
    } else {
        return;
    };

    let page_url = format!(
        "https://{PLAYER_HOST}/video-player.html?src={}",
        percent_encode_component(&video_url)
    );
    unsafe {
        let _ = player.web.Navigate(&HSTRING::from(page_url));
    }
    player.current_key = desired.key.clone();
}

fn apply_rect(player: &mut ActivePlayer, rect: (i32, i32, i32, i32), visible: bool) {
    let (x, y, w, h) = rect;
    let show = visible && w >= 40 && h >= 40;
    if show {
        if player.last_rect != rect || !player.visible {
            unsafe {
                let _ = MoveWindow(player.child_hwnd, x, y, w, h, true);
                let _ = player.controller.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                });
            }
            player.last_rect = rect;
        }
        if !player.visible {
            unsafe {
                let _ = ShowWindow(player.child_hwnd, SW_SHOWNA);
                let _ = player.controller.SetIsVisible(true);
            }
            player.visible = true;
        }
    } else if player.visible {
        unsafe {
            let _ = player.controller.SetIsVisible(false);
            let _ = ShowWindow(player.child_hwnd, SW_HIDE);
        }
        player.visible = false;
    }
}

pub fn open_or_sync(
    raw_src: String,
    base_dir: Option<PathBuf>,
    rect: (i32, i32, i32, i32),
    visible: bool,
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
        rect,
        visible,
        parent_hwnd,
    };

    let need_spawn = RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        rt.desired = Some(desired.clone());
        if let Some(player) = rt.player.as_mut() {
            if player.parent_hwnd == parent_hwnd {
                if player.current_key != desired.key {
                    navigate_player(player, &desired);
                }
                apply_rect(player, desired.rect, desired.visible);
                return false;
            }
            rt.player = None;
        }
        if rt.opening {
            return false;
        }
        rt.opening = true;
        true
    });

    if need_spawn {
        cx.spawn(async move |cx| {
            let _ = init_player(parent_hwnd, cx).await;
        })
        .detach();
    }
}

pub fn hide() {
    RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        if let Some(d) = rt.desired.as_mut() {
            d.visible = false;
        }
        if let Some(player) = rt.player.as_mut() {
            apply_rect(player, player.last_rect, false);
        }
    });
}

pub fn close() {
    RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        rt.desired = None;
        // 立即释放 WebView2 控制器与子窗口，归还 100-300MB Edge 子进程内存
        if let Some(player) = rt.player.take() {
            unsafe {
                let _ = player.web.ExecuteScript(
                    &HSTRING::from("var v=document.getElementById('v');if(v){v.pause();v.removeAttribute('src');v.load();}"),
                    &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))),
                );
            }
            drop(player);
        }
    });
}

async fn init_player(parent_hwnd: HWND, cx: &mut AsyncApp) -> Result<(), String> {
    let finish_err = |msg: String| {
        RUNTIME.with(|rt| rt.borrow_mut().opening = false);
        Err(msg)
    };
    let html_dir = match ensure_player_html_dir() {
        Ok(d) => d,
        Err(e) => return finish_err(e),
    };
    let profile_dir = html_dir.join("profile");
    let _ = std::fs::create_dir_all(&profile_dir);

    let child_hwnd = match unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            PCWSTR::null(),
            WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
            0,
            0,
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

    let (_env, controller, web) =
        match create_webview2(child_hwnd, &profile_dir, INIT_TIMEOUT, cx).await {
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

    // 接收播放器回传的视频时长与分辨率（无 ffmpeg 环境下也可补全元信息）
    let mut token = 0i64;
    unsafe {
        let _ = web.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(|_, args| {
                if let Some(a) = args {
                    let mut raw = PWSTR::null();
                    if a.TryGetWebMessageAsString(&mut raw).is_ok() {
                        let text = webview2_com::take_pwstr(raw);
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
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
                            RUNTIME.with(|rt| {
                                if let Some(desired) = rt.borrow().desired.as_ref() {
                                    let key = desired.key.clone();
                                    let local = resolve_local_image_path(
                                        &normalize_uri(&desired.raw_src),
                                        desired.base_dir.as_deref(),
                                    );
                                    if let Ok(mut map) = meta_store().lock() {
                                        let existing_poster = match map.get(&key) {
                                            Some(MetaEntry::Ready(m)) => m.poster.clone(),
                                            _ => None,
                                        };
                                        let meta = VideoMeta {
                                            poster: existing_poster,
                                            duration_secs: duration,
                                            width,
                                            height,
                                        };
                                        map.insert(key.clone(), MetaEntry::Ready(Arc::new(meta)));
                                    }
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
                                    image_cache::notify_ui_refresh();
                                }
                            });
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
        last_rect: (0, 0, 0, 0),
        visible: false,
    };

    RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        rt.opening = false;
        if let Some(desired) = rt.desired.clone() {
            if desired.parent_hwnd == parent_hwnd {
                navigate_player(&mut player, &desired);
                apply_rect(&mut player, desired.rect, desired.visible);
            }
        }
        rt.player = Some(player);
    });
    cx.update(|cx| cx.refresh_windows());
    Ok(())
}
