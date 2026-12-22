//! 基于 `gpui-kit 0.12.0` 组件体系的所见即所得 Markdown 工作区：
//! - 外壳与侧栏采用 MicaAlt 毛玻璃浮动面板，编辑纸面保持实心高对比度阅读平面
//! - 主页文档总览（`Breadcrumb` 面包屑、`Empty` 空状态卡片、`Tag` 数量徽章与统一菜单浮层）
//! - 编辑器顶部居中 `Toolbar` / `ToolbarGroup` 格式工具栏 + `Command` / `Kbd` / `FocusTrapElement` 命令面板
//! - `/` 斜杠快速插入面板、块级操作菜单、Emoji 选择器、代码块语言检索与统一右键菜单
//! - `AlertDialog` + `DialogTitle` / `DialogFooter` 未保存与删除确认，链接/图片/表格弹窗
//! - 原生 `Tree` 文件树、`TabBar`（segmented / underline）、`Clipboard`、`Notification`、`StatusBar`、`Scrollbar`、`Popover`、`Switch`、`Separator`、`Icon`
//! - 所有文件/目录对话框均为 GPUI 原生异步调用 + 后台线程读写，零卡顿、零重入崩溃


mod chrome;
mod editing;
mod editor_view;
mod home_view;
mod init;
mod ops;
mod overlays;
mod present;
mod state;
mod substates;
mod tabs;
mod types;

use chrome::menu;
use ops::{block_drag, table_drag, table_ui};
use substates::{
    ANIMATION_DEFER_RETRY, DocViewCache, FindState, FootnoteHoverState, GlobalSearchState,
    HomeSettingsState,
    MAX_ANIMATION_RETRIES, MemoryLifecycleState, OVERGROWN_GLYPH_ATLAS_BYTES, OverlayState,
    ReclaimTier, SourceModeState, ZoomState, jump_beacon_intensity,
};
use tabs::{DocTab, PendingClose};
use types::{
    EditorViewMode, FORMAT_BAR_HEIGHT, OverlayKind, ResizeAnchor, SidebarTab, UploadCleanup,
    ViewportAnchor,
};

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::command::CommandState;
use gpui_kit::component::input::{
    Editor, EditorState, Escape as InputEscape, GutterStyle, InputState, Paste as InputPaste,
    Replace as InputReplace, Search as InputSearch,
};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tree::TreeState;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, TitleBar, WindowExt, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Bounds, Context, DispatchPhase, Entity, ExternalPaths, FocusHandle, Focusable,
    FontWeight, Global, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseMoveEvent,
    ParentElement, PinchEvent, Pixels, Render, ScrollEvent, ScrollHandle, Styled, Subscription,
    UniformListScrollHandle, WeakEntity, Window, WindowBounds, WindowOptions, canvas, div, point,
    prelude::*, px, size, transparent_black,
};

use crate::Shell;
use crate::markdown::richtext::{LeafAddr, RichDoc};
use crate::media::{image_cache, mermaid_engine};
use crate::platform;
use crate::storage::{
    self, RecoveryData, WorkspacePrefs, fileio::FileFormat, fs_watch::WorkspaceWatcher,
    sidebar::FileEntry,
};
use crate::ui::{i18n::Locale, motion, theme};

pub struct ActiveWorkspace(pub Option<WeakEntity<MarkdownWorkspace>>);
impl Global for ActiveWorkspace {}

pub(crate) use editing::keymap::bind_keys;

pub fn save_recovery_on_exit(cx: &App) {
    let Some(weak) = cx.try_global::<ActiveWorkspace>().and_then(|w| w.0.as_ref()) else {
        return;
    };
    let Some(entity) = weak.upgrade() else {
        return;
    };
    let workspace = entity.read(cx);
    if workspace.hot_handoff_exiting {
        return;
    }
    storage::save_prefs(&workspace.prefs);
    workspace.save_all_recovery(cx);
}

fn content_hash(content: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(content, &mut hasher);
    std::hash::Hasher::finish(&hasher)
}

/// 从恢复数据重建文档：标为未保存，路径和文件格式照旧。
fn recovered_doc(recovery: RecoveryData) -> RichDoc {
    let mut doc = RichDoc::from_markdown(&recovery.content, recovery.file_path.map(PathBuf::from));
    doc.file_format = FileFormat {
        bom: recovery.bom,
        crlf: recovery.crlf,
        encoding: recovery.encoding,
    };
    doc.dirty = true;
    doc
}

pub fn open(
    cx: &mut App,
    initial_paths: Vec<PathBuf>,
    mut external_open_rx: futures::channel::mpsc::UnboundedReceiver<Vec<PathBuf>>,
    handoff: Option<(platform::updater::HotHandoffSnapshot, Option<String>)>,
) {
    let locale = cx.global::<Shell>().locale;
    let window_bounds = match handoff.as_ref().and_then(|(s, _)| s.window.as_ref()) {
        Some(geom) => {
            let rect = Bounds::new(
                point(px(geom.x), px(geom.y)),
                size(px(geom.width.max(820.0)), px(geom.height.max(560.0))),
            );
            if geom.maximized {
                WindowBounds::Maximized(rect)
            } else {
                WindowBounds::Windowed(rect)
            }
        }
        None => WindowBounds::Windowed(Bounds::centered(None, size(px(1340.), px(860.)), cx)),
    };
    let mut options = WindowOptions {
        window_bounds: Some(window_bounds),
        titlebar: Some(TitleBar::title_bar_options()),
        window_min_size: Some(size(px(820.), px(560.))),
        ..Default::default()
    };
    if theme::is_glass(cx)
        && let Some(backdrop) = platform::backdrop()
    {
        options.window_background = backdrop;
    }
    let dark = theme::is_dark(cx);

    let mut initial_files = Vec::new();
    let mut initial_dir = None;
    for path in initial_paths {
        if path.is_dir() {
            if initial_dir.is_none() {
                initial_dir = Some(path);
            }
        } else if path.is_file() {
            initial_files.push(path);
        }
    }
    let first_file = initial_files.first().cloned();
    let extra_files: Vec<PathBuf> = initial_files.into_iter().skip(1).collect();
    let opened_first_file = first_file.is_some();
    let has_handoff = handoff.is_some();

    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(locale.text("window_title"));
        platform::set_window_icon(window);
        platform::set_dark_frame(window, dark);
        let entity = cx.new(|cx| MarkdownWorkspace::new(first_file, initial_dir, window, cx));
        // 大文档不在创建窗口时同步解析：先出空白标签，再走后台解析替换进来
        let deferred_first = entity.update(cx, |this, _| this.pending_initial_open.take());
        if platform::bench_log::enabled() {
            // 首个文件在 MarkdownWorkspace::new 里同步解析时，首帧画出即为加载完成；转到后台的另记 doc_ready
            let with_doc = opened_first_file && deferred_first.is_none();
            window.on_next_frame(move |_, _| {
                platform::bench_log::mark("first_frame", if with_doc { "with_doc" } else { "" });
            });
        }
        if let Some(path) = deferred_first {
            entity.update(cx, |this, cx| this.open_file_from_path(path, window, cx));
        }
        // 热交接的状态还原放到窗口建好之后（见下方异步任务）：此闭包运行时 gpui-kit 的 Root 还没挂上，
        // 在这里弹通知会因窗口状态缺失直接 panic，新进程起不来、旧进程等不到 READY 只能回滚
        if !has_handoff && !extra_files.is_empty() {
            entity.update(cx, |this, cx| {
                for path in extra_files {
                    this.open_file_from_path(path, window, cx);
                }
            });
        }
        cx.set_global(ActiveWorkspace(Some(entity.downgrade())));
        // 有未保存的修改时，关窗先问要不要保存
        let weak = entity.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |this, cx| this.confirm_close(window, cx))
                .unwrap_or(true)
        });
        entity
    });

    // gpui-kit 1.0 起 open_window 返回 Task：窗口与 Root 在任务完成后才就绪，
    // Root 样式、热交接还原与单实例管道监听都要等它完成再按原顺序执行
    cx.spawn(async move |cx| {
        let (handle, entity) = match opening.await {
            Ok(opened) => opened,
            Err(error) => {
                eprintln!("failed to open Plume window: {error}");
                cx.update(|cx| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                });
                return;
            }
        };
        let is_glass = cx.update(|cx| theme::is_glass(cx));
        let _ = handle.update(cx, |_, window, cx| {
            gpui_kit::base::Root::update(window, cx, |root, _, _| {
                if is_glass {
                    root.style().background = Some(transparent_black().into());
                }
                root.style().text.font_family = Some(platform::UI_FONT.into());
                root.style().text.font_fallbacks = Some(theme::ui_fallbacks());
            });
        });

        // 新窗口里谁都没有焦点时按键没有去处，要点一下编辑区快捷键才能用：先把焦点放到编辑区
        let _ = handle.update(cx, |_, window, cx| {
            if window.focused(cx).is_none() {
                entity.update(cx, |this, cx| this.recover_lost_focus(window, cx));
            }
        });

        if let Some((snap, token)) = handoff {
            let entity = entity.clone();
            let _ = handle.update(cx, |_, window, cx| {
                let upgraded_to = snap.to_version.clone();
                entity.update(cx, |this, cx| {
                    this.restore_hot_handoff(snap, window, cx);
                });
                let notice = locale.format("settings_hot_updated_notice", "version", &upgraded_to);
                window.push_notification(Notification::success(notice), cx);
                platform::bring_window_to_front(window);
                window.activate_window();
                if let Some(tok) = token {
                    // 等待首帧调度完成后通过命名管道通知旧进程安全退出，实现视觉零空窗切换
                    window.on_next_frame(move |_, cx| {
                        cx.background_executor()
                            .spawn(async move {
                                let _ = platform::updater::signal_handoff_ready(&tok);
                            })
                            .detach();
                    });
                }
            });
        }

        // 监听单实例命名管道：后续从资源管理器双击或右键打开的 .md 文件直接在已有窗口新标签打开并置前
        let weak = entity.downgrade();
        cx.spawn(async move |cx| {
            use futures::StreamExt as _;
            while let Some(paths) = external_open_rx.next().await {
                let _ = handle.update(cx, |_, window, cx| {
                    platform::bring_window_to_front(window);
                    window.activate_window();
                    let _ = weak.update(cx, |this, cx| {
                        for path in paths {
                            if path.is_dir() {
                                this.switch_workspace(path, cx);
                            } else if path.is_file() {
                                this.open_file_from_path(path, window, cx);
                            }
                        }
                    });
                });
            }
        })
        .detach();

        // AI 工具接入（MCP）的命名管道服务端：放在单实例监听和热交接还原之后，不占冷启动的关键路径。
        // 桥接进程转来的工具调用逐个在 UI 线程执行，结果经通道回给管道线程。
        #[cfg(windows)]
        {
            let weak = entity.downgrade();
            cx.spawn(async move |cx| {
                use futures::StreamExt as _;
                let Some(data_dir) = storage::data_dir() else {
                    return;
                };
                // 顺便载入活动记录（含 Plume 没开着时 AI 做的修改），放在接收调用之前，免得和本次的记录交错
                let (started, history) = cx
                    .background_executor()
                    .spawn(async move {
                        let history = crate::agent::activity::default_dir()
                            .map(|dir| crate::agent::activity::read_recent(&dir, substates::agent::LOG_LIMIT))
                            .unwrap_or_default();
                        (crate::agent::host::start(&data_dir), history)
                    })
                    .await;
                let Some((_host, mut requests)) = started else {
                    let _ = weak.update(cx, |this, cx| {
                        this.agent.load_history(&history);
                        cx.notify();
                    });
                    return;
                };
                let _ = weak.update(cx, |this, cx| {
                    this.agent.load_history(&history);
                    cx.notify();
                });
                // 等用户确认时先到的、不能插队的调用
                let mut waiting = std::collections::VecDeque::new();
                loop {
                    let req = match waiting.pop_front() {
                        Some(req) => req,
                        None => match requests.next().await {
                            Some(req) => req,
                            None => break,
                        },
                    };
                    // 设置要求确认的操作：先弹卡片，等用户答复（最多 60 秒）。期间只读的调用照常处理，其余排队等着
                    let ask = handle
                        .update(cx, |_, window, cx| {
                            weak.update(cx, |this, cx| {
                                this.agent_ask_confirmation(&req.tool, &req.args, req.client.as_deref(), window, cx)
                            })
                        })
                        .ok()
                        .and_then(Result::ok)
                        .flatten();
                    if let Some((key, answer)) = ask {
                        use futures::future::{Either, select};
                        let timeout = Box::pin(cx.background_executor().timer(ops::agent_ops::CONFIRM_TIMEOUT));
                        let mut answered = select(answer, timeout);
                        let mut open = true;
                        let outcome = loop {
                            let event = if open {
                                select(&mut answered, requests.next()).await
                            } else {
                                Either::Left(((&mut answered).await, requests.next()))
                            };
                            match event {
                                Either::Left((Either::Left((Ok(true), _)), _)) => break ops::agent_ops::ConfirmAnswer::Allowed,
                                Either::Left((Either::Left(_), _)) => break ops::agent_ops::ConfirmAnswer::Declined,
                                Either::Left((Either::Right(_), _)) => {
                                    let _ = weak.update(cx, |this, cx| this.agent_clear_confirm(key, cx));
                                    break ops::agent_ops::ConfirmAnswer::TimedOut;
                                }
                                Either::Right((Some(next), _)) if crate::agent::tools::is_read_only(&next.tool) => {
                                    let result = run_agent_call(&next, handle, &weak, cx).await;
                                    let _ = next.reply.send(result);
                                }
                                Either::Right((Some(next), _)) => waiting.push_back(next),
                                Either::Right((None, _)) => open = false,
                            }
                        };
                        if let Some(err) = outcome.error() {
                            let _ = weak.update(cx, |this, cx| {
                                this.agent_note_declined(&req.tool, &req.args, req.client.as_deref(), req.session, &err);
                                cx.notify();
                            });
                            let _ = req.reply.send(Err(err));
                            continue;
                        }
                    }
                    let result = run_agent_call(&req, handle, &weak, cx).await;
                    let _ = req.reply.send(result);
                }
            })
            .detach();
        }
    })
    .detach();
}

/// 执行一次 AI 工具调用：先在界面线程上处理，要读写磁盘的部分放到后台
#[cfg(windows)]
async fn run_agent_call(
    req: &crate::agent::host::AgentRequest,
    handle: gpui_kit::AnyWindowHandle,
    weak: &WeakEntity<MarkdownWorkspace>,
    cx: &mut gpui_kit::AsyncApp,
) -> Result<serde_json::Value, crate::agent::tools::ToolError> {
    let closing = || crate::agent::tools::ToolError::new("unavailable", "The Plume window is closing");
    let outcome = handle
        .update(cx, |_, window, cx| {
            weak.update(cx, |this, cx| {
                this.agent_begin_call(&req.tool, &req.args, req.client.as_deref(), req.session, window, cx)
            })
        })
        .ok()
        .and_then(Result::ok);
    match outcome {
        Some(ops::agent_ops::AgentCallOutcome::Ready(res)) => res,
        Some(ops::agent_ops::AgentCallOutcome::Disk(job)) => {
            let (meta, disk_res) = cx.background_executor().spawn(async move { job.execute() }).await;
            weak.update(cx, |this, cx| this.agent_finish_disk_call(meta, disk_res, cx))
                .unwrap_or_else(|_| Err(closing()))
        }
        None => Err(closing()),
    }
}

/// 全文脚注引用索引：ASCII 小写标签 → 引用它的叶子（文档顺序）。
type FootnoteRefIndex = Arc<HashMap<String, Vec<LeafAddr>>>;

/// 行内视频播放器同步状态
#[derive(Clone, Copy, PartialEq, Eq)]
struct VideoSyncState {
    block_id: u64,
    rect: (i32, i32, i32, i32),
    visible: bool,
    dark: bool,
    audio_only: bool,
    clip_edges: u8,
    reduce_motion: bool,
}

/// 编辑器平滑滚动目标：跟踪指定叶子（排版后自动精修）或直接滚向指定纵向偏移。
#[derive(Clone, Copy, Debug)]
pub(in crate::workspace) enum ScrollAnimTarget {
    Leaf(LeafAddr),
    OffsetY,
}

/// 编辑器行/块增删时的双向亚像素流式位移状态（新增/回车向下展开、退格/删除向上收拢，不晃眼、不阻断连续输入）。
pub(in crate::workspace) struct FlowShiftAnim {
    pub(in crate::workspace) from_idx: usize,
    pub(in crate::workspace) spring: motion::Spring,
}

/// 正文页宽切换（标准 / 较宽 / 全宽）的零抖动 GPU 过渡状态：
/// 实际列宽首帧一步到位（避免多行文字逐帧跳行与滚动锚点拉扯抖动），
/// 以与全站视图切换同源的临界阻尼弹簧驱动纯 GPU 亚像素方向滑入 + 柔和显影。
pub(in crate::workspace) struct PageWidthAnim {
    /// 显影进度 0..1
    fade: motion::Spring,
    /// 水平微偏移（px），弹回 0
    slide: motion::Spring,
}

impl PageWidthAnim {
    /// 上一次的偏移剩得比这多，就算还看得出在滑
    const SLIDING: f32 = 2.0;

    /// `start_dx` 为起始偏移：变宽时为正（从原较窄左缘方向向外舒展），变窄时为负（向内收敛）。
    pub(in crate::workspace) fn new(start_dx: f32) -> Self {
        let mut fade = motion::Spring::new(0.0, motion::SPRING_PAGE_WIDTH);
        fade.animate_to(1.0);
        Self { fade, slide: Self::slide_from(start_dx) }
    }

    fn slide_from(dx: f32) -> motion::Spring {
        let mut slide = motion::Spring::new(dx, motion::SPRING_PAGE_WIDTH).with_rest(motion::PIXEL_REST);
        slide.animate_to(0.0);
        slide
    }

    /// 没播完又换了页宽：文字重新折行，要再显影一次；还在滑就让它从现在的位置接着滑完，不拽回起点
    pub(in crate::workspace) fn restart(&mut self, start_dx: f32) {
        let shown = self.fade.value().min(0.25);
        self.fade.jump(shown);
        self.fade.animate_to(1.0);
        if self.dx().abs() < Self::SLIDING {
            self.slide = Self::slide_from(start_dx);
        }
    }

    pub(in crate::workspace) fn dx(&self) -> f32 {
        self.slide.value()
    }

    pub(in crate::workspace) fn opacity(&self) -> f32 {
        0.28 + 0.72 * self.fade.value().clamp(0.0, 1.0)
    }

    fn on_frame_render(&mut self) {
        self.fade.on_frame_render();
        self.slide.on_frame_render();
    }

    fn is_moving(&self) -> bool {
        self.fade.is_moving() || self.slide.is_moving()
    }
}

/// 源码切回所见即所得后的目标块瞬时定位信标（820ms 柔和淡出，纯覆盖层零重排）。
pub(in crate::workspace) struct WysiwygJumpBeacon {
    pub(in crate::workspace) block_id: u64,
    pub(in crate::workspace) started: Instant,
    pub(in crate::workspace) reduced_motion: bool,
}

impl WysiwygJumpBeacon {
    pub(in crate::workspace) fn intensity_at(&self, now: Instant) -> f32 {
        jump_beacon_intensity(now.saturating_duration_since(self.started), self.reduced_motion)
    }

    pub(in crate::workspace) fn is_active_at(&self, now: Instant) -> bool {
        self.intensity_at(now) > 0.002
    }
}

/// 异步打开大文档时的过渡占位状态（从主页点击立即切入编辑页并柔和展示载入骨架，告别冷启动停顿硬切）。
pub(in crate::workspace) struct PendingDocOpen {
    pub(in crate::workspace) seq: u64,
    pub(in crate::workspace) title: String,
    pub(in crate::workspace) started: Instant,
    pub(in crate::workspace) from_home: bool,
    pub(in crate::workspace) preview: bool,
}

pub struct MarkdownWorkspace {
    doc: RichDoc,
    prefs: WorkspacePrefs,
    mode: EditorViewMode,
    /// `true` 时显示主页文档总览，`false` 显示当前文档编辑器。
    show_home: bool,
    /// 主页文档总览与设置中心的页面状态（标签、浏览目录、快照、设置页、检查更新、PicGo 验证）
    home: HomeSettingsState,
    /// 图像设置页：PicGo 路径输入框与自定义复制路径输入框
    picgo_path_input: Entity<InputState>,
    image_custom_path_input: Entity<InputState>,
    home_search_input: Entity<InputState>,
    sidebar_tab: SidebarTab,
    folder_root: Option<PathBuf>,
    /// 操作系统级工作区目录监听器（Windows `ReadDirectoryChangesW` / Linux `inotify` / macOS `FSEvents`）
    fs_watcher: WorkspaceWatcher,
    file_entries: Vec<FileEntry>,
    file_tree_state: Entity<TreeState>,
    outline_filter_input: Entity<InputState>,
    /// 常驻输入框的占位文字是按哪种语言写的；切换界面语言后要跟着换
    placeholder_locale: Locale,

    /// WYSIWYG 光标、选区与输入法状态（全文档统一在渲染态富文本上直接编辑）。
    cursor_leaf: Option<LeafAddr>,
    /// 选区锚点所在的叶子；`None` 表示和光标在同一个叶子。不同时就是跨块选区
    anchor_leaf: Option<LeafAddr>,
    cursor_anchor: usize,
    cursor_head: Caret,
    ime_marked_range: Option<Range<usize>>,
    dragging: bool,
    caret_blink_on: bool,
    caret_blink_epoch: u64,
    /// 编辑区光标亚像素滑行与柔和呼吸状态（Paint 阶段驱动，滚动零拖尾）
    caret_motion: Rc<RefCell<crate::ui::wysiwyg::CaretMotion>>,
    /// 叶子排版几何、虚拟化块高与块顶，以及按 `(标签页, 文档版本)` 缓存的统计、大纲等派生数据
    view_cache: DocViewCache,
    /// 排版列里正文（块手柄区右边）的左边缘，窗口坐标；表格浮动条按它对齐，不受单元格对齐方式影响
    content_left: Rc<Cell<f32>>,
    /// 排版列里正文的右边缘（窗口坐标），拖块时插入线画到这里
    content_right: Rc<Cell<f32>>,
    /// 光标块还没排版、先按块的位置滚过去了；下一帧排版好再精确对齐一次
    reveal_after_render: Cell<bool>,
    /// 已上传图床、等关标签或退出时再删的本地临时图片
    pending_upload_cleanup: RefCell<Vec<UploadCleanup>>,
    /// 公式块与 Mermaid 块最近一次画成功的图：编辑源码时新图出来之前先显示它，块不会一跳一跳
    last_math_preview: RefCell<HashMap<u64, Arc<mermaid_engine::MathImage>>>,
    last_mermaid_preview: RefCell<HashMap<u64, mermaid_engine::MermaidDiagram>>,
    /// 各 Mermaid 卡片里图表实际可用的宽度（上一帧量出来的）：按它光栅化，图不会再被 GPU 缩放
    mermaid_avail_w: Rc<RefCell<HashMap<u64, f32>>>,
    /// 白板阅读态卡片最近一次成图与实测可用宽度（重绘不跳高、按实测宽度清晰光栅化）
    last_whiteboard_preview: RefCell<HashMap<u64, crate::media::whiteboard_engine::WhiteboardDiagram>>,
    whiteboard_avail_w: Rc<RefCell<HashMap<u64, f32>>>,
    /// 白板阅读态卡片的源码哈希缓存：`block_id -> (doc.revision, dark, font_epoch, src_key)`，避免滚动时每帧重算 JSON 哈希
    whiteboard_src_keys: RefCell<HashMap<u64, (u64, bool, u64, u64)>>,
    /// 白板图片（`.excalidraw.svg`）里取回的场景，按图片地址缓存
    wb_image_scenes: RefCell<HashMap<String, editor_view::whiteboard_card::WbImageScene>>,
    /// 图片查看器（覆盖编辑区的浮层），没打开为 None
    image_viewer: Option<overlays::image_lightbox::ImageViewer>,
    /// 沉浸式白板编辑器会话浮层（打开时按需实例化，关闭即彻底释放位图与显存）
    whiteboard_editor: Option<ops::whiteboard_ops::ActiveWhiteboard>,
    /// 刚收尾、正在淡出的白板编辑层
    whiteboard_leaving: Option<ops::whiteboard_ops::LeavingWhiteboard>,
    /// 从白板跳去设置中心下载手写体时记下的来处，设置页凭它显示「返回白板」
    whiteboard_return: Option<ops::whiteboard_ops::WhiteboardReturn>,
    /// 最近一次白板写回落到的 `(标签, 块)`：收尾时据此知道新建的白板写进了哪一块
    whiteboard_last_write: Option<(u64, u64)>,
    /// 远程图床/磁盘白板异步拉取期间的即时加载过渡层
    whiteboard_loading: Option<ops::whiteboard_ops::LoadingWhiteboard>,
    whiteboard_loading_gen: u64,
    /// 正在后台上传图床的白板所属标签（`tab_id -> 进行中的上传数`）：这些标签不参与休眠，保证写回时块 ID 仍有效
    whiteboard_upload_tabs: HashMap<u64, u32>,
    /// 查看器收起后还要补画的帧数（让显存及时归还）
    image_viewer_flush_frames: u8,
    /// 沉浸式界面（专注模式等）：开着时只留编辑区，顶栏图标悬停才显示；会话状态，不进偏好
    immersive: Option<chrome::immersive::Immersive>,
    /// 演示（放映）模式的状态，放映时和 `ImmersiveKind::Present` 同时存在
    presentation: Option<present::Presentation>,
    /// 顶栏 `…` 菜单是否开着（专注模式下开着菜单时顶栏不隐去）
    more_menu_open: bool,
    /// 顶栏 `…` 菜单每次打开递增，用于重置二级子面板初始纵坐标
    more_menu_epoch: u64,
    /// 上一帧量到的工作区根节点、编辑卡片、编辑区（侧栏收起时编辑卡片能占的区域）在窗口里的位置，
    /// 图片查看器的展开 / 收起动画以它们为起止
    workspace_root_bounds: Rc<Cell<gpui_kit::Bounds<gpui_kit::Pixels>>>,
    editor_panel_bounds: Rc<Cell<gpui_kit::Bounds<gpui_kit::Pixels>>>,
    editor_area_bounds: Rc<Cell<gpui_kit::Bounds<gpui_kit::Pixels>>>,
    /// 顶栏以下的整块内容区（主页或文档页）：主页上打开白板草稿时编辑层铺在这里
    body_area_bounds: Rc<Cell<gpui_kit::Bounds<gpui_kit::Pixels>>>,

    /// 上一次已写盘的文档版本（WYSIWYG 模式下 O(1) 跳过重复序列化）
    last_recovery_rev: Option<u64>,
    /// 源码编辑器上次写恢复数据之后有没有动静（改字、移光标都算）
    source_touched: bool,
    /// 正在后台写源码编辑器的恢复数据
    source_autosaving: bool,
    /// 窗口切回时的工作区重扫防抖时间戳
    last_activation_rescan: Cell<Option<Instant>>,
    /// 源码模式的同步与后台解析调度状态（源码编辑器实体见 `source_editor`）
    source: SourceModeState,
    /// 斜杠菜单、围栏语言补全、块菜单、Emoji 选择器/补全与命令面板浮层及其动画版本号
    overlay: OverlayState,
    /// 目录树后台扫描代数（防并发旧扫描覆盖新目录切换）。
    tree_scan_gen: u64,
    /// 表格自由调整行列尺寸浮层状态。
    table_resize_block_id: Option<u64>,
    table_resize_hover: Option<(usize, usize)>,
    table_cols_input: Entity<InputState>,
    table_rows_input: Entity<InputState>,
    /// 表格行列把手、插入点、单元格选区（见 table_ui.rs）
    table_ui: table_ui::TableUi,
    table_geom: table_ui::TableGeomSlot,
    table_frames: table_ui::TableFrames,
    /// 拖动表格行列时的预览和落位动画（见 table_drag.rs）
    table_motion: RefCell<Option<table_drag::TableMotion>>,
    /// 拖动块手柄调整块位置（见 block_drag.rs）
    block_drag: Option<block_drag::BlockDrag>,
    /// 拖动的动画（让位、卡片浮起、空位、落下后的底色），渲染时每帧走一步
    block_motion: RefCell<block_drag::BlockMotion>,
    /// 大纲/编辑滚动补偿与先快后慢平滑滚动缓动器。
    /// 延后滚动定位的目标叶子与期望屏幕纵向比例（`None` 表示顶部 32px 留白，用于切回 WYSIWYG 排版后精修）
    pending_scroll_leaf: Option<(LeafAddr, Option<f32>)>,
    scroll_tween: motion::Spring,
    scroll_anim_target: Option<ScrollAnimTarget>,
    last_anim_scroll_y: Option<f32>,
    /// 段落聚焦模式（F8）聚光灯平滑透明度：全局非当前块透明度与旧/新聚焦块交叉淡入淡出。
    focus_dim_spring: motion::Spring,
    last_focus_block_id: Option<u64>,
    focus_spot: Option<(u64, u64, motion::Spring)>,
    /// 聚焦块切换计数与时间戳（供空行占位提示与左侧 `+` 手柄轻柔淡入，打字不重播）。
    focus_block_anim_epoch: u64,
    focus_block_changed_at: Instant,
    /// 最近一帧采样的系统减弱动画偏好（供不持有 `cx` 的内部编辑辅助方法遵循 `reduce_motion`）。
    last_reduce_motion: bool,

    /// 展开源码抽屉的 Mermaid 块 ID 及编辑器。
    editing_mermaid_id: Option<u64>,
    /// 当前显式点击展开源码编辑态的 HTML 块 ID（默认打开文档为 `None`，不自动展开首块 HTML 源码）
    editing_html_id: Option<u64>,
    /// 记录 HTML/公式块收起态（WYSIWYG 预览）实测高度，回缩时同步补偿滚动偏移以锁定视口锚点
    collapsed_block_heights: Rc<RefCell<HashMap<u64, f32>>>,
    mermaid_input: Entity<EditorState>,
    /// 光标正在正文行内编辑脚注引用 `[^label]` 时绑定的目标脚注定义 `(叶子, 定义块ID, 最近同步的标签)`，
    /// 保证在正文连续一次、二次、多次更新引用值时实时同步目标脚注定义。
    editing_footnote_def: Option<(LeafAddr, u64, String)>,
    /// 脚注批注带箭头浮层（鼠标悬停或单击脚注胶囊固定）、胶囊悬停态及延迟关闭版本号
    footnote: FootnoteHoverState,
    /// 行内正在播放的视频块 ID / 源地址，以及展开 HTML 源码编辑的视频块 ID。
    playing_video_id: Option<u64>,
    /// 最近一次因点外部收起的浮层和时间
    last_out_dismiss: Option<(OverlayKind, Instant)>,
    /// 打开着的自绘菜单（右键菜单和下拉按钮共用，见 menu.rs）
    app_menu: Option<menu::AppMenuState>,
    /// 自绘菜单退场淡出期间保留的最后快照
    exiting_app_menu: Option<menu::AppMenuState>,
    app_menu_epoch: usize,
    menu_geometry: Rc<RefCell<menu::MenuGeometry>>,
    playing_video_src: Option<String>,
    playing_video_started: Option<Instant>,
    editing_video_id: Option<u64>,
    video_source_input: Entity<EditorState>,
    /// 视频视口与编辑区滚动视口的最新布局边界（用于驱动嵌入式 WebView2 播放器跟随与裁剪）。
    video_viewport_bounds: Rc<RefCell<HashMap<u64, Bounds<Pixels>>>>,
    editor_scroll_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    /// 正在打开语言选择下拉菜单的代码块 ID 及搜索输入框。
    editing_code_lang_id: Option<u64>,
    code_lang_input: Entity<InputState>,
    /// 已折叠隐藏代码主体的代码块 ID 集合及最近一次主动折叠/展开的动画标记（带时间戳防虚拟化滚回误重播）。
    collapsed_code_blocks: HashSet<u64>,
    code_fold_anim: Option<(u64, u64, Instant)>,
    /// 任务列表复选框最近一次点击勾选的微弹动效标记 `(block_id, epoch, started)`。
    task_check_anim: Option<(u64, u64, Instant)>,
    /// HTML `<details>` 块展开/收起交互状态（按 `(block_id, details_index)` 存储）
    html_details_open: HashMap<(u64, usize), bool>,
    /// 选中图片的编辑面板（点击图片原子时展示）。
    selected_image: Option<(LeafAddr, usize)>,
    image_url_input: Entity<InputState>,
    image_alt_input: Entity<InputState>,

    /// 源码模式 `EditorState`。
    source_editor: Entity<EditorState>,

    /// `Ctrl+P` 命令面板状态（浮层快照见 `overlay.command_palette`）。
    command_state: Entity<CommandState>,
    /// 命令面板焦点陷阱句柄（搭配 `gpui-kit` `FocusTrapElement` 防止 Tab 逃逸到背后控件）。
    cmd_palette_focus: FocusHandle,
    global_search_focus: FocusHandle,
    /// 行内视频播放器上次同步的 (block_id, rect, visible)，帧间未变时跳过冗余 HWND 同步。
    last_video_sync: Rc<Cell<Option<VideoSyncState>>>,

    /// 查找 / 替换面板开合、匹配列表与当前匹配
    find: FindState,
    find_input: Entity<InputState>,
    replace_input: Entity<InputState>,
    /// 侧栏「搜索」页
    global_search: GlobalSearchState,
    global_search_input: Entity<InputState>,
    global_replace_input: Entity<InputState>,
    global_search_scroll: UniformListScrollHandle,

    /// 表情符号选择器的搜索框
    emoji_search_input: Entity<InputState>,
    /// 编辑器等比缩放倍率、捏合累积量与右上角缩放浮条
    zoom: ZoomState,
    /// 侧边栏、右侧快捷键抽屉与格式工具栏平滑开合动效器与拖拽状态。
    sidebar_tween: motion::Spring,
    sidebar_resizing: bool,
    shortcuts_open: bool,
    /// 顶栏 `…` 菜单当前展开的二级子面板与最近一次展开项（供退场与平滑滑移过渡）
    more_submenu: Option<chrome::more_menu::MoreSubmenu>,
    last_more_submenu: Option<chrome::more_menu::MoreSubmenu>,
    shortcuts_tween: motion::Spring,
    /// 右侧 AI 面板的宽度动画（含间隙）
    agent_panel_tween: motion::Spring,
    shortcuts_filter_input: Entity<InputState>,
    shortcuts_scroll: ScrollHandle,
    format_bar_tween: motion::Spring,
    /// 行/块增删时的双向流式亚像素位移动效（回车/插块下移展开、退格/删块上移收拢）
    flow_shift_anim: Option<FlowShiftAnim>,
    /// 正文页宽切换（标准 / 较宽 / 全宽）纯 GPU 亚像素过渡弹簧
    page_width_anim: Option<PageWidthAnim>,
    /// 源码切回 WYSIWYG 时的目标块瞬时定位信标（柔和淡出，帮助视线一眼落位）
    wysiwyg_jump_beacon: Option<WysiwygJumpBeacon>,
    /// AI 工具接入：状态胶囊、修改闪烁、窗口最近获得焦点的时间
    agent: substates::AgentUiState,
    /// 后台异步读取与解析文档时的过渡态（防大文档冷启动卡在主页后硬切）
    pending_doc_open: Option<PendingDocOpen>,
    /// 每次发起异步文档打开递增（区分多次请求的 UI 元素键与最新骨架）
    pending_doc_open_seq: u64,
    /// 仅在用户显式离开/取消时递增（不互相取消拖入/启动时的批量多文件打开）
    pending_doc_cancel_gen: u64,
    /// 侧栏单击预览打开的代数（连续单击不同文件时仅保留最后一次预览，不影响正式批量打开）
    pending_preview_gen: u64,
    /// 各浮层与视图切换的动效版本计数（仅在打开/切换时递增，避免输入时重复播动画）。
    view_anim_epoch: u64,
    view_anim_dir: motion::ViewDirection,
    editor_view_anim_epoch: u64,
    editor_view_anim_dir: motion::ViewDirection,
    sidebar_tab_anim_epoch: u64,
    /// 侧栏标签切换动画的滑动方向（往右边的标签切时向左滑）
    sidebar_tab_anim_dir: motion::ViewDirection,

    status_notice: Option<String>,
    /// 命令行直接打开的大文档：窗口先以空白标签出现，创建后交给后台解析再替换进来（见 `MarkdownWorkspace::new`）
    pending_initial_open: Option<PathBuf>,
    /// 上次写入恢复数据时内容的哈希，没变就不重复写
    last_recovery_hash: Option<u64>,
    /// Mermaid 源码、图片地址等输入框连续修改时只记一步撤销：(输入目标, 记录后的撤销深度)
    input_undo: Option<(u64, usize)>,
    suppress_sync: bool,
    scroll_handle: ScrollHandle,
    /// 大纲列表只画看得见的行（标题很多时每帧不用把几百行都建一遍）
    outline_scroll: UniformListScrollHandle,
    /// 大纲上次跟随到的标题：编辑器滚到新章节时才把大纲滚过去，用户自己翻大纲不会被拽回
    outline_followed: Cell<Option<usize>>,
    /// 大纲跟随的平滑滚动：(偏移的弹簧, 上一帧设下的偏移)。用户自己滚了大纲（偏移对不上）就停
    outline_scroll_anim: Cell<Option<(motion::Spring, f32)>>,
    /// 是否优先按光标所在块高亮大纲（点击大纲项或在当前视口内编辑/点击时为 true，用户主动滚轮滚动后置为 false 交由 Scroll-Spy 接管）。
    outline_prefer_cursor: Cell<bool>,
    /// 上一次稳定帧记录的视口锚点与正在执行的缩放/改窗大小视口还原锚点。
    viewport_anchor: Rc<RefCell<Option<ViewportAnchor>>>,
    pending_resize_anchor: Rc<RefCell<Option<ResizeAnchor>>>,
    /// 多标签页（见 tabs.rs）：当前标签的内容在上面那些字段里，`tabs[active_tab]` 只是占位
    tabs: Vec<DocTab>,
    active_tab: usize,
    next_tab_id: u64,
    tab_scroll: ScrollHandle,
    tab_scrolled_left: Cell<bool>,
    /// 多文档标签栏滑动指示条几何缓存（按标签 ID 记下相对滚动内容的 (left, width)）
    tab_lens_metrics: Rc<RefCell<tabs::bar_view::TabLensMetrics>>,
    /// 最近关闭的文件标签栈（供 `Ctrl+Shift+T` 一键恢复，最多保留 20 条）
    closed_tabs: Vec<PathBuf>,
    /// 当前活动标签对应的磁盘文件快照 `(mtime, size)`（用于识别外部修改/删除并避免自身保存误重载）
    active_disk_stamp: Option<tabs::DiskStamp>,
    /// 正在问“是否保存”的关窗/关标签
    pending_close: Option<PendingClose>,
    /// 动画安全（120fps+）的静默窗口内存生命周期状态机
    memory: MemoryLifecycleState,
    /// 方案 A 热更新握手成功后置为 `true`，退出旧进程时跳过未保存拦截与冗余崩溃恢复写入。
    hot_handoff_exiting: bool,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl MarkdownWorkspace {
    /// 判断当前是否正在进行任何弹簧动画、视图切换过渡、平滑滚动、块拖放、查看器或白板退场动画。
    /// 为 `true` 时，所有静默内存/显存回收任务自动让路推迟，保障全局 120fps+ 零掉帧。
    pub(in crate::workspace) fn has_active_animations(&self) -> bool {
        let now = Instant::now();
        self.sidebar_tween.is_moving()
            || self.shortcuts_tween.is_moving()
            || self.agent_panel_tween.is_moving()
            || self.format_bar_tween.is_moving()
            || self.focus_dim_spring.is_moving()
            || self.focus_spot.as_ref().is_some_and(|(_, _, s)| s.is_moving())
            || self.scroll_anim_target.is_some()
            || self.flow_shift_anim.as_ref().is_some_and(|a| a.spring.is_moving())
            || self.page_width_anim.as_ref().is_some_and(PageWidthAnim::is_moving)
            || self.source.beacon_active()
            || self.agent.flash.as_ref().is_some_and(|f| f.is_active_at(now))
            || self
                .wysiwyg_jump_beacon
                .as_ref()
                .is_some_and(|b| b.is_active_at(now))
            || self
                .code_fold_anim
                .as_ref()
                .is_some_and(|(_, _, t)| now.saturating_duration_since(*t) < Duration::from_millis(350))
            || self
                .task_check_anim
                .as_ref()
                .is_some_and(|(_, _, t)| now.saturating_duration_since(*t) < Duration::from_millis(350))
            || self.block_motion_animating()
            || self.image_viewer.is_some()
            || self.image_viewer_flush_frames > 0
            || self.whiteboard_editor.is_some()
            || self.whiteboard_leaving.is_some()
            || self.whiteboard_loading.is_some()
            || self.exiting_app_menu.is_some()
            || self.overlay.exiting_command_palette.is_some()
            || self.pending_doc_open.is_some()
            || self.block_drag.is_some()
            || self.sidebar_resizing
            || self.dragging
            || self.memory.in_transition_grace(now)
    }

    /// 工作区是否只剩单个未修改的空白未命名占位标签（关闭全部文档回主页后为 `true`）。
    fn has_only_empty_untitled_tab(&self) -> bool {
        self.tabs.len() == 1
            && self.doc.file_path.is_none()
            && !self.doc.dirty
            && self.doc.blocks.len() <= 1
            && self.doc.blocks.first().is_none_or(|b| {
                b.rich_text().is_some_and(|rt| rt.src().trim().is_empty())
            })
    }

    /// 渲染入口 O(1) 观测视图过渡动画版本号与滚动偏移，零分配维护动画保护宽限期与滚停静默回收。
    fn observe_render_memory_signals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let sig = (
            self.view_anim_epoch,
            self.editor_view_anim_epoch,
            self.sidebar_tab_anim_epoch,
            self.home.tab_anim_epoch,
            self.home.settings_anim_epoch,
        );
        self.memory.observe_anim_epochs(sig, now);

        if !self.show_home && self.mode == EditorViewMode::Wysiwyg {
            let scroll_y = f32::from(self.scroll_handle.offset().y);
            if let Some(epoch) = self.memory.observe_scroll_y(scroll_y, now) {
                self.spawn_post_scroll_reclaim(epoch, window, cx);
            }
        }
    }

    /// 单实例合并的滚停静默回收器：整个连续滚动会话只派生 1 个异步任务，滚停 600ms 且无动画后执行轻量回收。
    fn spawn_post_scroll_reclaim(&self, epoch: u64, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |weak, cx| {
            let mut wait = ReclaimTier::PostScroll.default_delay();
            let mut anim_retries = 0u8;
            loop {
                cx.background_executor().timer(wait).await;
                let next_wait = weak.update_in(cx, |ws, window, cx| {
                    if !ws.memory.is_current(ReclaimTier::PostScroll, epoch) {
                        return None;
                    }
                    if ws.show_home || ws.mode != EditorViewMode::Wysiwyg {
                        ws.memory.scroll_timer_running = false;
                        return None;
                    }
                    let delay = ReclaimTier::PostScroll.default_delay();
                    if let Some(last) = ws.memory.last_scroll_at {
                        let elapsed = last.elapsed();
                        if elapsed < delay {
                            return Some(delay - elapsed);
                        }
                    }
                    if ws.has_active_animations() && anim_retries < MAX_ANIMATION_RETRIES {
                        anim_retries += 1;
                        return Some(ANIMATION_DEFER_RETRY);
                    }
                    ws.memory.scroll_timer_running = false;
                    ws.execute_memory_reclaim(ReclaimTier::PostScroll, window, cx);
                    None
                });
                match next_wait {
                    Ok(Some(d)) => wait = d,
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// 调度一档动画安全的静默窗口内存回收任务（同通道新请求自动作废旧任务；唤醒时若动画未结束则顺延让路）。
    pub(in crate::workspace) fn schedule_memory_reclaim(
        &mut self,
        tier: ReclaimTier,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let epoch = self.memory.arm(tier);
        let initial_delay = tier.default_delay();
        cx.spawn_in(window, async move |weak, cx| {
            let mut wait = initial_delay;
            let mut anim_retries = 0u8;
            loop {
                cx.background_executor().timer(wait).await;
                let next_wait = weak.update_in(cx, |ws, window, cx| {
                    if !ws.memory.is_current(tier, epoch) {
                        return None;
                    }
                    // 窗口最小化时请求帧已暂停，不必等动画；其余档位严格避开任何活跃动画，确保 120fps+
                    if tier != ReclaimTier::WindowMinimize
                        && ws.has_active_animations()
                        && anim_retries < MAX_ANIMATION_RETRIES
                    {
                        anim_retries += 1;
                        return Some(ANIMATION_DEFER_RETRY);
                    }
                    ws.execute_memory_reclaim(tier, window, cx);
                    None
                });
                match next_wait {
                    Ok(Some(d)) => wait = d,
                    _ => break,
                }
            }
        })
        .detach();
    }

    fn execute_memory_reclaim(
        &mut self,
        tier: ReclaimTier,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match tier {
            ReclaimTier::PostScroll => {
                if self.show_home || self.mode != EditorViewMode::Wysiwyg {
                    return;
                }
                let released = image_cache::release_offscreen_gpu_textures_now();
                image_cache::drain_dropped_images(window);
                #[cfg(windows)]
                {
                    if released > 0 {
                        platform::trim_window_gpu_memory(window, None, false, false);
                    }
                    platform::collect_allocator_light();
                }
                let _ = released;
            }
            ReclaimTier::PostTabClose => {
                image_cache::drain_dropped_images(window);
                self.clear_unused_source_editor(window, cx);
                #[cfg(windows)]
                {
                    let shrink_buffers = self.show_home || self.tabs.len() <= 2;
                    platform::trim_window_gpu_memory(
                        window,
                        Some(OVERGROWN_GLYPH_ATLAS_BYTES),
                        shrink_buffers,
                        false,
                    );
                    platform::compact_process_heap();
                }
            }
            ReclaimTier::PostTabSwitch => {
                if self.show_home {
                    return;
                }
                self.reclaim_closed_doc_media(false, window);
                self.clear_unused_source_editor(window, cx);
                #[cfg(windows)]
                {
                    platform::trim_window_gpu_memory(
                        window,
                        Some(OVERGROWN_GLYPH_ATLAS_BYTES),
                        true,
                        false,
                    );
                    platform::compact_process_heap();
                }
            }
            ReclaimTier::HomeIdle => {
                if !self.show_home || self.memory.home_idle_trimmed {
                    return;
                }
                self.hibernate_all_clean_bg_tabs();
                self.doc.release_inline_views(|_| false);
                self.reclaim_closed_doc_media(true, window);
                self.clear_unused_source_editor(window, cx);
                #[cfg(windows)]
                {
                    // 不置 force_render_pending（膨胀字形页已在 PostTabClose 收敛为紧凑单页），
                    // 避免立刻唤醒 VSync 重绘把刚释放的 16.6MB 深度缓冲与工作集拉回。
                    platform::trim_window_gpu_memory(window, None, true, true);
                    platform::compact_process_heap();
                    if self.has_only_empty_untitled_tab() {
                        platform::trim_process_working_set();
                    }
                }
                self.memory.home_idle_trimmed = true;
            }
            ReclaimTier::WindowBlur => {
                if window.is_window_active() || self.memory.blur_trimmed {
                    return;
                }
                image_cache::release_all_gpu_textures();
                image_cache::drain_dropped_images(window);
                self.hibernate_all_clean_bg_tabs();
                self.release_offscreen_inline_views();
                crate::markdown::highlight::release_engine();
                self.clear_unused_source_editor(window, cx);
                #[cfg(windows)]
                {
                    platform::trim_window_gpu_memory(window, None, true, true);
                    platform::compact_process_heap();
                    platform::trim_process_working_set();
                }
                self.memory.blur_trimmed = true;
            }
            ReclaimTier::WindowMinimize => {
                if self.memory.window_visible || self.memory.minimize_suspended {
                    return;
                }
                self.hibernate_all_clean_bg_tabs();
                self.doc.release_inline_views(|_| false);
                self.reclaim_closed_doc_media(true, window);
                self.clear_unused_source_editor(window, cx);
                #[cfg(windows)]
                {
                    platform::suspend_window_gpu_for_minimize(window);
                    platform::compact_process_heap();
                    platform::trim_process_working_set();
                }
                self.memory.minimize_suspended = true;
            }
        }
    }
}

impl Focusable for MarkdownWorkspace {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}


impl Render for MarkdownWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        platform::bench_log::frame_begin();
        self.observe_render_memory_signals(window, cx);
        if self.show_home {
            image_cache::release_all_gpu_textures();
        }
        // 查看器先算：收起动画结束时它会把原图纹理排进释放队列，紧接着这里就能放掉
        let image_viewer = self.render_image_viewer(window, cx);
        image_cache::drain_dropped_images(window);
        self.sync_immersive(window, cx);
        self.sync_presentation(window, cx);
        self.sync_placeholders(window, cx);
        if let Some(vid_id) = self.playing_video_id
            && !self.doc.blocks.iter().any(|b| b.id() == vid_id && b.video_src().is_some())
        {
            self.stop_inline_video();
        }
        if let Some(edit_id) = self.editing_video_id
            && !self.doc.blocks.iter().any(|b| b.id() == edit_id && b.video_src().is_some())
        {
            self.editing_video_id = None;
        }
        if self.doc.dirty
            && let Some(tab) = self.tabs.get_mut(self.active_tab)
        {
            tab.preview = false;
        }

        self.tick_smooth_scroll(window);

        if let Some(anim) = &mut self.flow_shift_anim {
            anim.spring.on_frame_render();
            if anim.spring.is_moving() {
                window.request_animation_frame();
            } else {
                self.flow_shift_anim = None;
            }
        }
        if let Some((_, _, started)) = self.code_fold_anim
            && started.elapsed() >= Duration::from_millis(320)
        {
            self.code_fold_anim = None;
        }
        if let Some((_, _, started)) = self.task_check_anim
            && started.elapsed() >= Duration::from_millis(280)
        {
            self.task_check_anim = None;
        }
        self.last_reduce_motion = cx.reduce_motion();
        // 段落聚焦模式（F8）聚光灯平滑透明度推进
        let want_focus_dim = if self.prefs.focus_mode { 0.30 } else { 1.0 };
        if (self.focus_dim_spring.target() - want_focus_dim).abs() > 0.001 {
            if cx.reduce_motion() {
                self.focus_dim_spring.jump(want_focus_dim);
            } else {
                self.focus_dim_spring
                    .animate_to_with(want_focus_dim, motion::SPRING_FOCUS_DIM);
            }
        }
        self.focus_dim_spring.on_frame_render();
        let cur_focus_bid = self.doc.blocks.get(self.current_block_index()).map(|b| b.id());
        if cur_focus_bid != self.last_focus_block_id {
            self.focus_block_anim_epoch = self.focus_block_anim_epoch.wrapping_add(1);
            self.focus_block_changed_at = Instant::now();
            if self.prefs.focus_mode
                && !self.show_home
                && !cx.reduce_motion()
                && let (Some(prev), Some(cur)) = (self.last_focus_block_id, cur_focus_bid)
            {
                let mut sp = motion::Spring::new(0.0, motion::SPRING_FOCUS_DIM);
                sp.animate_to(1.0);
                self.focus_spot = Some((prev, cur, sp));
            }
            self.last_focus_block_id = cur_focus_bid;
        }
        if self.focus_dim_spring.is_moving() {
            window.request_animation_frame();
        }
        if let Some((_, _, sp)) = &mut self.focus_spot {
            sp.on_frame_render();
            if sp.is_moving() {
                window.request_animation_frame();
            } else {
                self.focus_spot = None;
            }
        }
        if let Some(anim) = &mut self.page_width_anim {
            anim.on_frame_render();
            if anim.is_moving()
                && !cx.reduce_motion()
                && !self.show_home
                && self.presentation.is_none()
                && self.mode == EditorViewMode::Wysiwyg
            {
                window.request_animation_frame();
            } else {
                self.page_width_anim = None;
            }
        }
        // 兜底：离开了主页却没走 `show_editor_area`（例如从主页打开文件、没换成就停在原文档上）时，
        // 不能让清空过的源码编辑器露出来接输入
        if !self.show_home && self.source.parked.is_some() && self.pending_doc_open.is_none() {
            cx.defer_in(window, |this, window, cx| {
                if !this.show_home {
                    this.ensure_source_loaded(window, cx);
                }
            });
        }
        // 源码模式与 WYSIWYG 双向切换的目标行/块定位信标逐帧淡出，结束后零开销归零
        let now = Instant::now();
        if self.mode == EditorViewMode::SourceCode && !self.show_home {
            let source_beacon_alive = self
                .source
                .beacon
                .borrow()
                .as_ref()
                .is_some_and(|b| b.is_active_at(now));
            if source_beacon_alive {
                window.request_animation_frame();
            } else if self.source.beacon.borrow().is_some() {
                self.source.beacon.borrow_mut().take();
            }
            if let Some(clear_at) = self.source.ruler_clear_at
                && now >= clear_at
            {
                self.source.ruler_clear_at = None;
                self.source.overview_ruler.clear(cx);
            }
        } else if self.source.beacon.borrow().is_some() || self.source.ruler_clear_at.is_some() {
            self.source.clear_beacon(cx);
        }
        if let Some(beacon) = &self.wysiwyg_jump_beacon {
            if !self.show_home
                && self.mode == EditorViewMode::Wysiwyg
                && self.presentation.is_none()
                && beacon.is_active_at(now)
            {
                window.request_animation_frame();
            } else {
                self.wysiwyg_jump_beacon = None;
            }
        }
        if let Some(flash) = &self.agent.flash {
            if flash.is_active_at(now) && flash.tab_id == self.active_tab_id() {
                if !self.show_home && self.mode == EditorViewMode::Wysiwyg && self.presentation.is_none() {
                    window.request_animation_frame();
                }
            } else if !flash.is_active_at(now) {
                self.agent.flash = None;
            }
        }

        self.sidebar_tween.on_frame_render();
        self.format_bar_tween.on_frame_render();
        self.shortcuts_tween.on_frame_render();
        self.agent_panel_tween.on_frame_render();
        self.fit_side_panels(cx);
        if self.sidebar_tween.is_moving()
            || self.format_bar_tween.is_moving()
            || self.shortcuts_tween.is_moving()
            || self.agent_panel_tween.is_moving()
        {
            window.request_animation_frame();
        }

        let pal = theme::palette(cx);
        // 沉浸模式（专注模式等）铺满整个窗口：不留四周间距，编辑卡片不要圆角和边框，顶栏浮在上面
        let chrome_hidden = self.chrome_hidden();
        let gap = px(theme::GAP);
        let body_gap = if chrome_hidden { px(0.) } else { gap };
        let target_sidebar_w = self.prefs.sidebar_width.clamp(210.0, 420.0);
        let full_sidebar_outer_w = target_sidebar_w + theme::GAP;
        let anim_outer_w = self.sidebar_tween.value().max(0.0);
        let shortcuts_outer_w = self.shortcuts_tween.value().max(0.0);
        let command_palette_overlay = self.render_command_palette_overlay(pal, anim_outer_w, window, cx);
        let global_search_overlay = self.render_global_search_overlay(pal, anim_outer_w, window, cx);
        let app_menu_overlay = self.render_app_menu(pal, window, cx);
        let shortcuts_drawer = self
            .render_shortcuts_drawer(pal, shortcuts_outer_w, cx)
            .filter(|_| !self.chrome_hidden());
        let agent_panel_outer_w = self.agent_panel_tween.value().max(0.0);
        let agent_panel = self
            .render_agent_side_panel(pal, agent_panel_outer_w, window, cx)
            .filter(|_| !self.chrome_hidden());
        let review_left = if self.show_home { 0.0 } else { anim_outer_w };
        let agent_review_bar =
            self.render_agent_review_bar(pal, review_left, agent_panel_outer_w + shortcuts_outer_w, window, cx);

        let workspace_body: AnyElement = if self.show_home {
            self.render_home_page(pal, window, cx)
        } else {
            // 白板编辑浮层或图片看图器完全展开后跳过正文/源码块树与查找/缩放捕获层渲染，
            // 保留同尺寸占位与滚动/测量节点，把完整帧率留给画板/看图器交互与动画
            // （进场淡入过程中正文还在底下透出来，不会先闪一块空白）
            let img_viewer_open = self.image_viewer.as_ref().is_some_and(|v| v.fully_open());
            let overlay_occludes =
                self.whiteboard_editor.as_ref().is_some_and(|a| a.fully_open()) || img_viewer_open;
            let editor_column = if overlay_occludes {
                v_flex()
                    .id("editor-drop-zone")
                    .relative()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(pal.paper_bg)
                    .when(!chrome_hidden, |d| {
                        d.rounded(px(theme::PANEL_RADIUS)).border_1().border_color(pal.panel_border)
                    })
                    // 沉浸模式下顶栏浮在最上面：留出同样高的空白纸面，顶栏浮现时不压住正文，拖动区也不挡点击
                    .when(chrome_hidden, |d| d.pt(px(chrome::top_bar::TOP_BAR_HEIGHT)))
                    .child(div().flex_1().w_full().h_full().min_w_0().min_h_0())
                    .child(measure_bounds(self.editor_panel_bounds.clone()))
            } else {
                let main_area: AnyElement = match self.mode {
                    EditorViewMode::SourceCode => div()
                        .flex_1()
                        .w_full()
                        .h_full()
                        .min_w_0()
                        .min_h_0()
                        .pt(px(14.))
                        .px(px(16.))
                        .child(
                            Editor::new(&self.source_editor)
                                .appearance(false)
                                .bordered(false)
                                .font(theme::mono_font())
                                .text_size(px(self.font_size()))
                                .line_height(gpui_kit::relative(1.65))
                                .gutter_style(
                                    GutterStyle::default()
                                        .with_gap(px(18.))
                                        .with_line_number_color(pal.text_dimmed.opacity(0.75))
                                        .with_active_line_number_color(pal.text),
                                )
                                .size_full(),
                        )
                        .into_any_element(),

                    // 放映时文档画在盖住整个窗口的放映层里，这里留空
                    EditorViewMode::Wysiwyg if self.presenting() => div().into_any_element(),
                    EditorViewMode::Wysiwyg => self.render_wysiwyg_document(pal, None, window, cx),
                };

                // 在捕获阶段拦截编辑器区域内的 Ctrl+滚轮 与 触控板双指捏合缩放，
                // 兼顾 WYSIWYG 与源码两种模式，且缩放时阻止文档跟着上下滚动。
                let zoom_ws = cx.entity().downgrade();
                let zoom_capture_layer = canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let ws_scroll = zoom_ws.clone();
                        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture
                                || !(event.modifiers.control || event.modifiers.platform)
                                || !bounds.contains(&event.position)
                            {
                                return;
                            }
                            if window.has_active_dialog(cx) {
                                return;
                            }
                            let mut handled = false;
                            let _ = ws_scroll.update(cx, |this, cx| {
                                if !this.show_home && !this.document_covered() && this.app_menu.is_none() {
                                    this.handle_editor_ctrl_wheel(event, cx);
                                    handled = true;
                                }
                            });
                            if handled {
                                cx.stop_propagation();
                            }
                        });

                        let ws_pinch = zoom_ws.clone();
                        window.on_mouse_event(move |event: &PinchEvent, phase, window, cx| {
                            if phase != DispatchPhase::Capture || !bounds.contains(&event.position) {
                                return;
                            }
                            if window.has_active_dialog(cx) {
                                return;
                            }
                            let mut handled = false;
                            let _ = ws_pinch.update(cx, |this, cx| {
                                if !this.show_home && !this.document_covered() && this.app_menu.is_none() {
                                    this.handle_editor_pinch(event, cx);
                                    handled = true;
                                }
                            });
                            if handled {
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .inset_0();

                let zoom_hud = self.render_editor_zoom_hud(pal, window, cx);
                let pending_from_home = self.pending_doc_open.as_ref().is_some_and(|p| p.from_home);
                let loading_overlay: Option<AnyElement> = self.pending_doc_open.as_ref().and_then(|p| {
                    let show_skel = p.started.elapsed() >= Duration::from_millis(65);
                    if !p.from_home && !show_skel {
                        return None;
                    }
                    let locale = Self::locale(cx);
                    let skel_c = cx.theme().skeleton;
                    let card_inner = v_flex()
                        .w_full()
                        .max_w(px(680.))
                        .px(px(48.))
                        .pt(px(56.))
                        .gap(px(18.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(10.))
                                .child(
                                    gpui_kit::component::spinner::Spinner::new()
                                        .icon(Icon::default().path("icons/loader-circle.svg"))
                                        .with_size(gpui_kit::component::Size::Size(px(16.)))
                                        .color(pal.accent)
                                        .ease(gpui_kit::linear),
                                )
                                .child(
                                    div()
                                        .text_size(px(15.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(pal.text)
                                        .truncate()
                                        .child(p.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(pal.text_muted)
                                        .child(locale.text("doc_opening")),
                                ),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .gap(px(12.))
                                .pt(px(8.))
                                .child(div().w(gpui_kit::relative(0.42)).h(px(22.)).rounded(px(6.)).bg(skel_c))
                                .child(div().w(gpui_kit::relative(0.92)).h(px(13.)).rounded(px(5.)).bg(skel_c))
                                .child(div().w(gpui_kit::relative(0.84)).h(px(13.)).rounded(px(5.)).bg(skel_c))
                                .child(div().w(gpui_kit::relative(0.68)).h(px(13.)).rounded(px(5.)).bg(skel_c)),
                        );
                    let body = div()
                        .id(("doc-open-loading", p.seq))
                        .absolute()
                        .inset_0()
                        .flex()
                        .justify_center()
                        .bg(if p.from_home {
                            pal.paper_bg
                        } else {
                            pal.paper_bg.opacity(0.90)
                        })
                        .occlude()
                        .when(show_skel, |d| {
                            d.child(motion::animate_popover_dir(
                                card_inner,
                                ("doc-open-skel", p.seq),
                                motion::PopoverDirection::Up(8.0),
                            ))
                        });
                    Some(body.into_any_element())
                });
                let main_content: AnyElement = if pending_from_home {
                    div().flex_1().w_full().h_full().min_w_0().min_h_0().into_any_element()
                } else if self.editor_view_anim_epoch > 0 {
                    motion::animate_view_dir(
                        div()
                            .flex_1()
                            .w_full()
                            .h_full()
                            .min_w_0()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(main_area),
                        ("editor-view-anim", self.editor_view_anim_epoch),
                        self.editor_view_anim_dir,
                    )
                    .into_any_element()
                } else {
                    main_area
                };
                let main_area = div()
                    .relative()
                    .flex_1()
                    .w_full()
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(main_content)
                    .child(zoom_capture_layer)
                    .when_some(zoom_hud, |d, hud| d.child(hud))
                    .when_some(loading_overlay, |d, ov| d.child(ov));

                let fmt_h = self.format_bar_tween.value().max(0.0);
                let show_format_bar =
                    self.mode == EditorViewMode::Wysiwyg && !self.prefs.focus_mode && fmt_h > 0.5;
                let find_overlay = self.render_find_overlay(pal, window, cx);

                // 编辑主面板使用实心不透明纸面（不使用 MicaAlt），同时原生支持拖拽图片与视频文件自动缓存渲染
                v_flex()
                    .id("editor-drop-zone")
                    .relative()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(pal.paper_bg)
                    .when(!chrome_hidden, |d| {
                        d.rounded(px(theme::PANEL_RADIUS)).border_1().border_color(pal.panel_border)
                    })
                    // 沉浸模式下顶栏浮在最上面：留出同样高的空白纸面，顶栏浮现时不压住正文，拖动区也不挡点击
                    .when(chrome_hidden, |d| d.pt(px(chrome::top_bar::TOP_BAR_HEIGHT)))
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.border_2().border_color(pal.accent)
                    })
                    // 标签栏在编辑器卡片顶部，全高标签 + 底部强调指示条 + 1px 分隔线（段落聚焦与专注模式下收起）
                    .when(!self.prefs.focus_mode && !chrome_hidden, |d| d.child(self.render_tab_bar(pal, window, cx)))
                    .when(show_format_bar, |d| {
                        let slide_y = (fmt_h - FORMAT_BAR_HEIGHT) * 0.35;
                        d.child(
                            div()
                                .w_full()
                                .h(px(fmt_h))
                                .overflow_hidden()
                                .opacity((fmt_h / FORMAT_BAR_HEIGHT).clamp(0.0, 1.0))
                                .child(motion::offset(0.0, slide_y, self.render_format_bar(pal, cx))),
                        )
                    })
                    .child(main_area)
                    .when(!chrome_hidden, |d| d.child(self.render_status_bar(pal, cx)))
                    .when_some(find_overlay, |d, ov| d.child(ov))
                    .child(measure_bounds(self.editor_panel_bounds.clone()))
            };

            // 侧边栏固定占 0 号槽位（收起时宽 0px），确保右侧 `editor_column` 永远保持稳定子节点索引，
            // 避免展开/隐藏瞬间切换 sibling index 导致 GPUI 重建编辑区子元素状态而闪烁。
            let sidebar_visible = anim_outer_w > 0.5 && !img_viewer_open;
            let sidebar_opacity = (anim_outer_w / full_sidebar_outer_w).clamp(0.0, 1.0);
            let can_resize = self.prefs.sidebar_open && !self.chrome_hidden() && !self.sidebar_tween.is_moving();
            // 拖拽越界橡皮筋拉伸或打开微过冲时同步伸缩侧栏卡片宽度，避免与拖拽把手之间露出缝隙
            let inner_sidebar_w = if self.sidebar_resizing {
                (anim_outer_w - theme::GAP).max(180.0)
            } else {
                target_sidebar_w.max(anim_outer_w - theme::GAP)
            };

            let sidebar_slot = h_flex()
                .id("sidebar-slot")
                .flex_none()
                .w(px(anim_outer_w))
                .h_full()
                .overflow_hidden()
                .opacity(sidebar_opacity)
                .when(sidebar_visible, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .w(px(inner_sidebar_w))
                            .h_full()
                            .child(self.render_sidebar(pal, window, cx)),
                    )
                    .child(
                        div()
                            .id("sidebar-resize-handle")
                            .flex_none()
                            .w(gap)
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(can_resize, |h| {
                                h.cursor_col_resize()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.sidebar_resizing = true;
                                            cx.stop_propagation();
                                            cx.notify();
                                        }),
                                    )
                                    .child(
                                        div()
                                            .w(px(3.))
                                            .h(px(36.))
                                            .rounded(px(999.))
                                            .bg(if self.sidebar_resizing {
                                                pal.accent.opacity(0.75)
                                            } else {
                                                transparent_black()
                                            })
                                            .hover(move |s| s.bg(pal.accent.opacity(0.55))),
                                    )
                            }),
                    )
                });

            h_flex()
                .relative()
                .size_full()
                .min_w_0()
                .min_h_0()
                .child(sidebar_slot)
                .child(editor_column)
                .child(measure_bounds(self.editor_area_bounds.clone()))
                .into_any_element()
        };

        self.sync_inline_video_overlay(window, cx);

        let whiteboard_overlay = self.render_whiteboard_layers(window, cx);
        let present_layer = self.render_presentation_layer(pal, window, cx);

        v_flex()
            .id("workspace-drop-zone")
            .relative()
            .font(theme::ui_font())
            .track_focus(&self.focus_handle)
            .key_context(editing::keymap::KEY_CONTEXT)
            .on_action(cx.listener(|this, _: &editing::keymap::EditorTab, window, cx| this.on_editor_tab(false, window, cx)))
            .on_action(cx.listener(|this, _: &editing::keymap::EditorShiftTab, window, cx| this.on_editor_tab(true, window, cx)))
            .on_action(cx.listener(|this, _: &InputSearch, window, cx| {
                if window.has_active_dialog(cx) || this.document_covered() {
                    return;
                }
                if this.show_home && !this.home.settings_open {
                    this.focus_home_search(window, cx);
                } else if !this.show_home {
                    this.open_find_panel(false, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &InputReplace, window, cx| {
                if window.has_active_dialog(cx) || this.show_home || this.document_covered() {
                    return;
                }
                this.open_find_panel(true, window, cx);
            }))
            // 源码模式粘贴网页、Word 内容时先转成 Markdown；不是这种情况就放行给输入框
            .capture_action(cx.listener(|this, _: &InputPaste, window, cx| {
                if this.paste_html_into_source(window, cx) {
                    cx.stop_propagation();
                }
            }))
            // 焦点在输入框里时 Esc 走的是这个动作，不会变成下面的按键事件
            .capture_action(cx.listener(|this, _: &InputEscape, _, cx| {
                if this.block_drag_escape(cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &InputEscape, window, cx| {
                // 居中浮层开着时 Esc 归它，不能先关掉底下的查找条
                if this.find.open && !this.centered_overlay_open() {
                    this.close_find_panel(true, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.bg(pal.accent.opacity(0.08))
            })
            .on_drop(cx.listener(Self::on_external_paths_drop))
            // 菜单开着时先接管方向键、回车和 Esc（焦点留在原处，和斜杠菜单一样）
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                // 正拖着块时 Esc 先取消拖动，不能同时关掉别的东西或退出专注模式
                if ev.keystroke.key == "escape" && this.block_drag_escape(cx) {
                    cx.stop_propagation();
                    return;
                }
                if this.app_menu.is_some() && this.handle_app_menu_key(ev.keystroke.key.as_str(), window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                this.track_immersive_pointer(ev.position.y, cx);
                if this.sidebar_resizing {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        let raw_w = f32::from(ev.position.x) - theme::GAP;
                        let clamped_w = raw_w.clamp(210.0, 420.0);
                        // 超出 210~420 范围时施加橡皮筋阻尼（最多 ±18px），松手弹簧回弹到边界
                        let visual_w = if raw_w < 210.0 {
                            210.0 + motion::rubber_band(raw_w - 210.0, 18.0, 0.55)
                        } else if raw_w > 420.0 {
                            420.0 + motion::rubber_band(raw_w - 420.0, 18.0, 0.55)
                        } else {
                            raw_w
                        };
                        let target_outer = visual_w + theme::GAP;
                        if (clamped_w - this.prefs.sidebar_width).abs() > 0.5
                            || (target_outer - this.sidebar_tween.value()).abs() > 0.3
                        {
                            this.prefs.sidebar_width = clamped_w;
                            this.sidebar_tween.jump(target_outer);
                            cx.notify();
                        }
                    } else {
                        this.sidebar_resizing = false;
                        this.sidebar_tween.animate_to(this.sidebar_outer_target());
                        storage::save_prefs(&this.prefs);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.sidebar_resizing {
                        this.sidebar_resizing = false;
                        this.sidebar_tween.animate_to(this.sidebar_outer_target());
                        storage::save_prefs(&this.prefs);
                        cx.notify();
                    }
                }),
            )
            .size_full()
            .bg(pal.canvas_bg)
            .text_color(pal.text)
            .when(!chrome_hidden, |d| d.child(self.render_top_bar(pal, window, cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .px(body_gap)
                    .pb(body_gap)
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .relative()
                            .size_full()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                div()
                                    .flex_1()
                                    .h_full()
                                    .min_w_0()
                                    .min_h_0()
                                    .child(motion::animate_view_dir(
                                        div()
                                            .size_full()
                                            .min_w_0()
                                            .min_h_0()
                                            .child(workspace_body),
                                        ("view-switch-anim", self.view_anim_epoch),
                                        self.view_anim_dir,
                                    )),
                            )
                            .when_some(shortcuts_drawer, |d, drawer| d.child(drawer))
                            .when_some(agent_panel, |d, panel| d.child(panel))
                            .child(measure_bounds(self.body_area_bounds.clone())),
                    ),
            )
            .child(measure_bounds(self.workspace_root_bounds.clone()))
            // 放映层盖住整个窗口，顶栏仍浮在它上面
            .children(present_layer)
            // 沉浸模式下顶栏浮在编辑区上方（后画才盖得住），图标悬停才浮现
            .when(chrome_hidden, |d| d.child(self.render_top_bar(pal, window, cx)))
            .children(image_viewer)
            .children(whiteboard_overlay)
            .children(agent_review_bar)
            .when_some(command_palette_overlay, |d, ov| d.child(ov))
            .when_some(global_search_overlay, |d, ov| d.child(ov))
            .children(app_menu_overlay)
            // 基准模式：最后画的元素，paint 时记下这一帧的耗时
            .when(platform::bench_log::enabled(), |d| {
                d.child(canvas(|_, _, _| (), |_, _, _, _| platform::bench_log::frame_end()).absolute().size_0())
            })
    }
}

/// 铺满父元素、不参与交互的测量层：每帧把父元素在窗口里的位置记下来（父元素需为 relative）
fn measure_bounds(slot: Rc<Cell<gpui_kit::Bounds<gpui_kit::Pixels>>>) -> impl IntoElement {
    gpui_kit::canvas(move |bounds, _, _| slot.set(bounds), |_, _, _, _| {})
        .absolute()
        .top_0()
        .left_0()
        .size_full()
}
