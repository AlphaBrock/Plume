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
const key = params.get('key') || '';
const v = document.getElementById('v');
const err = document.getElementById('err');
let reported = false;
function postMeta() {
  if (reported || !window.chrome || !window.chrome.webview) return;
  reported = true;
  const msg = {
    key,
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
        // 本地视频路径解析失败时停止旧视频播放并清空键，避免旧视频画面残留到新卡片上
        unsafe {
            let _ = player.web.ExecuteScript(
                &HSTRING::from("var v=document.getElementById('v');if(v){v.pause();v.removeAttribute('src');v.load();}"),
                &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))),
            );
        }
        player.current_key = desired.key.clone();
        return;
    };

    let page_url = format!(
        "https://{PLAYER_HOST}/video-player.html?src={}&key={}",
        percent_encode_component(&video_url),
        percent_encode_component(&desired.key),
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

    // 绝不在持有 RefCell 借用期间调用跨进程 COM / Win32 API（STA 消息泵可能重入 WebMessageReceived 触发 BorrowMutError）。
    let (existing_player, stale_player, need_spawn) = RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        rt.desired = Some(desired.clone());
        if let Some(player) = rt.player.take() {
            if player.parent_hwnd == parent_hwnd {
                return (Some(player), None, false);
            }
            if rt.opening {
                return (None, Some(player), false);
            }
            rt.opening = true;
            return (None, Some(player), true);
        }
        if rt.opening {
            return (None, None, false);
        }
        rt.opening = true;
        (None, None, true)
    });

    drop(stale_player);

    if let Some(mut player) = existing_player {
        if player.current_key != desired.key {
            navigate_player(&mut player, &desired);
        }
        apply_rect(&mut player, desired.rect, desired.visible);
        // 归还播放器前确认期间未被 close() 清空；若已关闭则在锁外立即销毁。
        let keep = RUNTIME.with(|rt| {
            let mut rt = rt.borrow_mut();
            if rt.desired.is_some() && rt.player.is_none() {
                rt.player = Some(player);
                true
            } else {
                false
            }
        });
        let _ = keep;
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
            d.visible = false;
        }
        rt.player.take()
    });
    if let Some(mut player) = player {
        let rect = player.last_rect;
        apply_rect(&mut player, rect, false);
        let drop_it = RUNTIME.with(|rt| {
            let mut rt = rt.borrow_mut();
            if rt.desired.is_some() && rt.player.is_none() {
                rt.player = Some(player);
                None
            } else {
                Some(player)
            }
        });
        drop(drop_it);
    }
}

pub fn close() {
    // 先移出 player 并释放 RefCell 借用，再执行 COM ExecuteScript / Close / DestroyWindow
    let player = RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        rt.desired = None;
        rt.player.take()
    });
    if let Some(player) = player {
        unsafe {
            let _ = player.web.ExecuteScript(
                &HSTRING::from("var v=document.getElementById('v');if(v){v.pause();v.removeAttribute('src');v.load();}"),
                &ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(()))),
            );
        }
        drop(player);
    }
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
                                let local = resolve_local_image_path(
                                    &normalize_uri(&desired.raw_src),
                                    desired.base_dir.as_deref(),
                                );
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

    let desired_opt = RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        rt.opening = false;
        rt.desired.clone()
    });
    // 若初始化期间调用方已 close()（desired == None）或切换了父窗口，立即在锁外销毁播放器避免泄漏 WebView2 进程。
    let Some(desired) = desired_opt.filter(|d| d.parent_hwnd == parent_hwnd) else {
        drop(player);
        return Ok(());
    };
    navigate_player(&mut player, &desired);
    apply_rect(&mut player, desired.rect, desired.visible);
    let discard = RUNTIME.with(|rt| {
        let mut rt = rt.borrow_mut();
        if rt.desired.as_ref().is_some_and(|d| d.parent_hwnd == parent_hwnd) {
            rt.player.replace(player)
        } else {
            Some(player)
        }
    });
    drop(discard);
    cx.update(|cx| cx.refresh_windows());
    Ok(())
}
