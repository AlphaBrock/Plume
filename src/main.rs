//! Plume：桌面端所见即所得 Markdown 编辑器。
#![cfg_attr(windows, windows_subsystem = "windows")]

mod agent;
mod asr;
mod export;
mod links;
mod markdown;
mod media;
mod platform;
mod search;
mod spell;
mod storage;
mod sync;
#[cfg(test)]
mod tests;
mod ui;
mod whiteboard;
mod workspace;

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::{App, AssetSource, Global, QuitMode, SharedString, WindowAppearance, application};

use storage::{MotionPreference, ThemePreference, UiScalePreference};
use ui::i18n::Locale;
use ui::theme;

pub const LOGO: &str = "logo.svg";

/// 应用程序级的界面语言、主题与毛玻璃状态。
pub struct Shell {
    pub locale: Locale,
    pub dark: bool,
    /// Windows 11 22H2+ 默认启用 MicaAlt 毛玻璃；旧系统或 `--no-glass` 为纯色。
    pub glass: bool,
    /// 跟随系统深浅色。
    pub follow_system: bool,
    /// 界面语言跟随系统（没有保存过语言选择）。
    pub system_language: bool,
}

impl Global for Shell {}

struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO {
            return Ok(Some(Cow::Borrowed(include_bytes!("../icon.svg"))));
        }
        if let Some(preview) = whiteboard::session::previews::load(path) {
            return Ok(Some(preview));
        }
        gpui_kit::assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        gpui_kit::assets::AllAssets.list(path)
    }
}

pub fn apply_theme_preference(
    pref: ThemePreference,
    active_window: Option<&mut gpui_kit::Window>,
    cx: &mut App,
) {
    let system_dark = matches!(
        cx.window_appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    let (dark, follow_system) = match pref {
        ThemePreference::System => (system_dark, true),
        ThemePreference::Light => (false, false),
        ThemePreference::Dark => (true, false),
    };
    {
        let shell = cx.global_mut::<Shell>();
        shell.dark = dark;
        shell.follow_system = follow_system;
    }
    theme::apply(cx);
    let active_id = active_window.as_ref().map(|w| w.window_handle().window_id());
    if let Some(window) = active_window {
        platform::set_dark_frame(window, dark);
        window.refresh();
    }
    let other_windows: Vec<_> = cx
        .windows()
        .into_iter()
        .filter(|h| Some(h.window_id()) != active_id)
        .collect();
    if !other_windows.is_empty() {
        cx.defer(move |cx| {
            for handle in other_windows {
                let _ = handle.update(cx, |_, window, _| {
                    platform::set_dark_frame(window, dark);
                    window.refresh();
                });
            }
        });
    }
    cx.refresh_windows();
}

/// 按语言选择切换界面，`None` 为跟随系统。
pub fn apply_language(language: Option<&str>, active_window: Option<&mut gpui_kit::Window>, cx: &mut App) {
    cx.global_mut::<Shell>().system_language = language.is_none();
    apply_locale(locale_for(language), active_window, cx);
    cx.refresh_windows();
}

fn apply_locale(
    locale: Locale,
    active_window: Option<&mut gpui_kit::Window>,
    cx: &mut App,
) {
    {
        let shell = cx.global_mut::<Shell>();
        if shell.locale == locale {
            return;
        }
        shell.locale = locale;
    }
    let active_id = active_window.as_ref().map(|w| w.window_handle().window_id());
    if let Some(window) = active_window {
        window.set_window_title(locale.text("window_title"));
        window.refresh();
    }
    let other_windows: Vec<_> = cx
        .windows()
        .into_iter()
        .filter(|h| Some(h.window_id()) != active_id)
        .collect();
    if !other_windows.is_empty() {
        cx.defer(move |cx| {
            for handle in other_windows {
                let _ = handle.update(cx, |_, window, _| {
                    window.set_window_title(locale.text("window_title"));
                    window.refresh();
                });
            }
        });
    }
    cx.refresh_windows();
}

pub fn apply_ui_scale_preference(
    pref: UiScalePreference,
    active_window: Option<&mut gpui_kit::Window>,
    cx: &mut App,
) {
    let code = pref.code();
    #[cfg(windows)]
    {
        platform::set_initial_ui_scale_spec(code);
        let active_id = active_window.as_ref().map(|w| w.window_handle().window_id());
        if let Some(window) = active_window {
            platform::apply_window_ui_scale(window, code);
        }
        let other_windows: Vec<_> = cx
            .windows()
            .into_iter()
            .filter(|h| Some(h.window_id()) != active_id)
            .collect();
        if !other_windows.is_empty() {
            cx.defer(move |cx| {
                for handle in other_windows {
                    let _ = handle.update(cx, |_, window, _| {
                        platform::apply_window_ui_scale(window, code);
                    });
                }
            });
        }
    }
    #[cfg(not(windows))]
    let _ = (code, active_window, cx);
}

pub fn apply_motion_preference(pref: MotionPreference, cx: &mut App) {
    use gpui_kit::base::ReduceMotionPreference;
    let pref = match pref {
        MotionPreference::System => ReduceMotionPreference::System,
        MotionPreference::Reduce => ReduceMotionPreference::Reduce,
        MotionPreference::Full => ReduceMotionPreference::Allow,
    };
    gpui_kit::base::set_reduce_motion_preference(pref, cx);
    cx.refresh_windows();
}

/// 窗口程序看不到 stderr，把 panic 追加写到临时目录，便于排查启动或运行期异常。
fn install_panic_log() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let path = std::env::temp_dir().join("plume-panic.log");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            use std::io::Write;
            let _ = writeln!(file, "[{}] {info}", platform::now_string());
        }
        default_hook(info);
    }));
}

#[cfg(windows)]
fn handle_integration_cli(args: &[String], locale: Locale) -> Option<i32> {
    use platform::shell_integration;

    let has = |flag: &str| args.iter().any(|a| a == flag);
    let result = if has("--register-integration") {
        shell_integration::current_exe_path()
            .and_then(|exe| shell_integration::register_all(&exe, locale))
    } else if has("--unregister-integration") {
        shell_integration::unregister_all()
    } else if has("--register-context-menu") {
        shell_integration::current_exe_path()
            .and_then(|exe| shell_integration::register_context_menu(&exe, locale))
    } else if has("--unregister-context-menu") {
        shell_integration::unregister_context_menu()
    } else if has("--register-file-assoc") {
        shell_integration::current_exe_path()
            .and_then(|exe| shell_integration::register_file_association(&exe, locale))
    } else if has("--unregister-file-assoc") {
        shell_integration::unregister_file_association()
    } else {
        return None;
    };

    Some(if result.is_ok() { 0 } else { 1 })
}

fn collect_initial_paths(args: &[String]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut skip_next = false;
    for a in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if a == "--hot-handoff" || a == "--handoff-token" {
            skip_next = true;
            continue;
        }
        if a.starts_with("--") {
            continue;
        }
        let p = PathBuf::from(a);
        if p.exists() {
            // 相对路径的上级是空字符串，侧栏“文件”就找不到所在目录
            out.push(std::path::absolute(&p).unwrap_or(p));
        }
    }
    out
}

fn flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}

fn resolve_initial_locale(args: &[String], prefs: &storage::WorkspacePrefs) -> Locale {
    if args.iter().any(|a| a == "--english") {
        return Locale::English;
    }
    if args.iter().any(|a| a == "--chinese") {
        return Locale::Chinese;
    }
    locale_for(prefs.language.as_deref())
}

/// 保存的语言选择对应的界面语言；没有选择时跟随系统。
fn locale_for(language: Option<&str>) -> Locale {
    language.map_or_else(platform::system_locale, Locale::from_host)
}

fn main() {
    platform::bench_log::mark("main", "");
    install_panic_log();

    // `Plume.exe mcp`：AI 工具（MCP 客户端）通过标准输入输出启动的桥接进程。
    // 必须在单实例转发、热更新残留清理和 GPUI 初始化之前分流：它不开窗口，也不能把请求转交给已在运行的窗口
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(agent::bridge::run_stdio(&args));
    }
    platform::enable_dpi_awareness();
    platform::updater::cleanup_stale_old_binary();
    media::mermaid_engine::remove_legacy_disk_caches();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let prefs = storage::load_prefs();
    #[cfg(windows)]
    platform::set_initial_ui_scale_spec(prefs.ui_scale.code());
    let motion_pref = prefs.motion;
    let locale = resolve_initial_locale(&args, &prefs);

    #[cfg(windows)]
    if let Some(code) = handle_integration_cli(&args, locale) {
        std::process::exit(code);
    }

    let handoff_path = flag_value(&args, "--hot-handoff").map(PathBuf::from);
    let handoff_token = flag_value(&args, "--handoff-token");
    let is_hot_handoff = handoff_path.is_some();
    let handoff_payload = handoff_path
        .as_deref()
        .and_then(platform::updater::load_and_remove_handoff_snapshot)
        .map(|snap| (snap, handoff_token.clone()));

    let initial_paths = collect_initial_paths(&args);

    // 单实例模式：若 Plume 已在运行，把待打开的文件/目录转交给已有窗口并置前；
    // 热更新交接启动（--hot-handoff）时旧进程正等待本实例就绪握手，必须绕过单实例转发。
    #[cfg(windows)]
    if !is_hot_handoff
        && !has("--new-window")
        && platform::single_instance::try_forward_to_existing(&initial_paths)
    {
        return;
    }

    #[cfg(windows)]
    let external_open_rx = platform::single_instance::spawn_listener();

    let theme_pref = if has("--dark") {
        ThemePreference::Dark
    } else if has("--light") {
        ThemePreference::Light
    } else {
        prefs.theme_mode
    };

    let shell = Shell {
        locale,
        dark: matches!(theme_pref, ThemePreference::Dark),
        glass: !has("--no-glass") && platform::backdrop().is_some(),
        follow_system: matches!(theme_pref, ThemePreference::System),
        system_language: prefs.language.is_none(),
    };

    application()
        .with_assets(Assets)
        .with_http_client(Arc::new(platform::WinHttpClient::new()))
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            apply_motion_preference(motion_pref, cx);
            theme::register_fonts(cx);
            workspace::bind_keys(cx);
            cx.set_quit_mode(QuitMode::Explicit);
            cx.set_global(shell);
            cx.on_window_closed(|cx, _| {
                workspace::save_recovery_on_exit(cx);
                cx.quit();
            })
            .detach();
            cx.on_app_quit(|_| {
                storage::flush_prefs();
                storage::history::flush();
                async {}
            })
            .detach();
            // 退出时删掉 AI 工具接入的发现文件，桥接进程不再连过来（被强杀留下的由下次启动和桥接进程清理）
            #[cfg(windows)]
            cx.on_app_quit(|_| {
                agent::host::shutdown();
                async {}
            })
            .detach();

            if cx.global::<Shell>().follow_system {
                let dark = matches!(
                    cx.window_appearance(),
                    WindowAppearance::Dark | WindowAppearance::VibrantDark
                );
                cx.global_mut::<Shell>().dark = dark;
            }
            theme::apply(cx);
            workspace::open(cx, initial_paths, external_open_rx, handoff_payload);
        });
}

#[cfg(test)]
mod language_tests {
    use super::*;

    fn resolve(args: &[&str], language: Option<&str>) -> Locale {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let mut prefs = storage::WorkspacePrefs::default();
        prefs.language = language.map(str::to_string);
        resolve_initial_locale(&args, &prefs)
    }

    #[test]
    fn launch_flags_win_over_the_saved_language_and_no_choice_follows_the_system() {
        for saved in [None, Some("zh_CN"), Some("en_US")] {
            assert_eq!(resolve(&["--english"], saved), Locale::English);
            assert_eq!(resolve(&["--chinese"], saved), Locale::Chinese);
        }
        assert_eq!(resolve(&[], Some("zh_CN")), Locale::Chinese);
        assert_eq!(resolve(&[], Some("en_US")), Locale::English);
        assert_eq!(resolve(&[], None), platform::system_locale());
    }
}
