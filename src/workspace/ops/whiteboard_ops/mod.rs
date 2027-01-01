//! 工作区白板操作协调：
//! - 写回目标全部使用稳定 ID（`tab_id` + `block_id` / `old_url`），绝不依赖会漂移的数组下标；
//! - 所有离开/切换路径共用统一同步收尾入口 `close_whiteboard_editor_if_open`，保证切标签/关窗/切源码不丢修改；
//! - 插入新建白板按 PicGo 配置自动路由（已开启图床上传 → 先同步写入内联块，再后台上传官方 `.excalidraw.svg`，成功后按块 ID 换成图片链接；
//!   未开启 → 内联 JSON）。先写内联保证文档立即变脏，关窗/关标签/磁盘重载的未保存保护全部生效，上传途中退出也不丢画作；
//! - 解析失败拒绝覆盖原块；目标块被删除时兜底插到该文档末尾并提示，绝不静默丢弃。

mod layers;
mod save;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, Entity, Focusable as _, Window};

use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::media::image_cache;
use crate::storage::ImageInsertAction;
use crate::whiteboard::WbError;
use crate::whiteboard::codec::file::{self, SceneExtras};
use crate::whiteboard::codec::svg_embed;
use crate::whiteboard::core::model::Element;
use crate::whiteboard::platform as wb_platform;
use crate::whiteboard::render::measure;
use crate::whiteboard::session::{SessionOutcome, WhiteboardSession};
use crate::ui::motion::{SPRING_ENTER, SPRING_LEAVE, Spring};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::substates::asr::DictationTarget;
use crate::workspace::types::{EditorViewMode, SettingsPage};

use save::{WhiteboardTarget, WhiteboardWrite, apply_write_to_doc};

/// 白板草稿存放位置：应用数据目录下的 `whiteboard/scratch.excalidraw`
fn scratch_board_path() -> Option<PathBuf> {
    crate::storage::data_dir().map(|dir| dir.join("whiteboard").join("scratch.excalidraw"))
}

/// 白板草稿编辑期间的自动保存。正常关闭时删掉；下次打开时它还在，说明上次没能正常关闭
struct ScratchAutosave {
    path: PathBuf,
    /// 收尾之后还没写完的那次自动保存不能再落盘
    epoch: Mutex<u64>,
}

impl ScratchAutosave {
    fn new(board: &Path) -> Self {
        Self { path: board.with_extension("autosave.excalidraw"), epoch: Mutex::new(0) }
    }

    fn global() -> Option<&'static Self> {
        static SLOT: OnceLock<Option<ScratchAutosave>> = OnceLock::new();
        SLOT.get_or_init(|| scratch_board_path().as_deref().map(Self::new)).as_ref()
    }

    fn epoch(&self) -> u64 {
        *self.epoch.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self, epoch: u64, json: &str) -> std::io::Result<()> {
        let current = self.epoch.lock().unwrap_or_else(|e| e.into_inner());
        if *current != epoch {
            return Ok(());
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::storage::fileio::write_atomic(&self.path, json.as_bytes())
    }

    fn clear(&self) {
        let mut current = self.epoch.lock().unwrap_or_else(|e| e.into_inner());
        *current += 1;
        let _ = std::fs::remove_file(&self.path);
    }

    /// 上次没正常关闭时留下的内容读得出来就转正成草稿
    fn promote(&self, board: &Path) {
        let _guard = self.epoch.lock().unwrap_or_else(|e| e.into_inner());
        if std::fs::read_to_string(&self.path).is_ok_and(|text| file::load(text.trim()).is_some()) {
            let _ = std::fs::rename(&self.path, board);
        }
    }
}

type WhiteboardDoneHandler =
    Box<dyn FnOnce(&mut MarkdownWorkspace, SessionOutcome, &mut Window, &mut Context<MarkdownWorkspace>)>;

/// 工作区当前打开的白板编辑会话及其同步收尾回调。
pub(in crate::workspace) struct ActiveWhiteboard {
    pub(in crate::workspace) session: Entity<WhiteboardSession>,
    pub(in crate::workspace) on_done: Option<WhiteboardDoneHandler>,
    /// 进场进度 0 → 1（弹簧）
    pub(in crate::workspace) open: Spring,
    /// 进场弹簧是否已经起跳：等会话画完第一帧再起跳
    started: bool,
    /// 是否由异步加载过渡层无缝接管（已在位，仅做原地交叉淡入不再重复上移）
    from_loading: bool,
    /// 这块白板从哪儿打开的：从白板跳去设置下载手写体后，凭它回到同一块白板
    origin: WhiteboardReturn,
    /// 画完要写回文档的哪里；崩溃恢复按同样的方式把画作放进恢复数据
    target: Option<WhiteboardTarget>,
    /// 恢复数据里已经有这块白板没写回的内容
    recovery_written: bool,
}

/// 从设置中心「返回白板」要回到哪里。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum WhiteboardReturn {
    /// 白板草稿（`from_home`：是不是从主页打开的）
    Scratch { from_home: bool },
    /// 文档里的白板：按稳定块 ID 依次找（白板写回或图床上传后块 ID 会变，新的排在前面）；
    /// 找不到且是新建的白板（`new_after` 为插入位置）时就在原处再新建一块
    Doc {
        tab_id: u64,
        blocks: Vec<u64>,
        new_after: Option<Option<u64>>,
    },
}

impl ActiveWhiteboard {
    /// 进场已经走完：此时才可以跳过底下正文的渲染
    pub(in crate::workspace) fn fully_open(&self) -> bool {
        self.started && !self.open.is_moving()
    }
}

/// 远程图床 / 磁盘白板拉取与首帧准备期间的即时过渡浮层：
/// 点击「编辑白板」瞬间立刻平滑升起，就绪后原地交叉淡出交给真实白板，消除等待停顿与硬切。
pub(in crate::workspace) struct LoadingWhiteboard {
    pub(in crate::workspace) seq: u64,
    pub(in crate::workspace) title: String,
    pub(in crate::workspace) open: Spring,
    pub(in crate::workspace) closing: bool,
}

impl LoadingWhiteboard {
    pub(in crate::workspace) fn is_active(&self) -> bool {
        !self.closing
    }
}

/// 已经写回收尾、正在淡出的编辑层：只剩画面，不接收任何输入，淡完即销毁并回收纹理
pub(in crate::workspace) struct LeavingWhiteboard {
    session: Entity<WhiteboardSession>,
    fade: Spring,
}

impl MarkdownWorkspace {
    pub(in crate::workspace) fn is_picgo_upload_enabled(&self) -> bool {
        self.prefs.image_insert_action == ImageInsertAction::Upload
    }

    fn whiteboard_default_dir(&self) -> PathBuf {
        self.asset_base_dir()
            .or_else(crate::storage::home_dir)
            .unwrap_or_else(std::env::temp_dir)
    }

    /// 新建白板入口（`/` 斜杠菜单、工具栏、命令面板）：
    /// - 源码模式下直接插入空 ```` ```excalidraw ```` 围栏块；
    /// - WYSIWYG 模式下直接打开沉浸式白板编辑器，保存时按 PicGo 配置自动路由模式 A / 模式 B；
    /// - 新建后什么都没画直接关闭，什么都不插入。
    pub(in crate::workspace) fn insert_whiteboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != EditorViewMode::Wysiwyg {
            let empty = crate::whiteboard::empty_board_json();
            self.insert_source_snippet(&format!("\n```excalidraw\n{empty}\n```\n"), window, cx);
            return;
        }
        let cur_idx = self.current_block_index();
        let after_block_id = self.doc.blocks.get(cur_idx).map(RichBlock::id);
        let target = WhiteboardTarget::NewAfter {
            tab_id: self.active_tab_id(),
            after_block_id,
        };
        let origin = WhiteboardReturn::Doc {
            tab_id: self.active_tab_id(),
            blocks: Vec::new(),
            new_after: Some(after_block_id),
        };
        self.close_transient_overlays();
        let recover = target.clone();
        self.open_whiteboard_session_with(
            Vec::new(),
            SceneExtras::default(),
            origin,
            window,
            cx,
            move |this, outcome, window, cx| {
                let Some(elements) = outcome.saved_elements else {
                    return;
                };
                if elements.is_empty() && outcome.extras.passthrough.is_empty() {
                    return;
                }
                if this.is_picgo_upload_enabled() {
                    let alt = Self::locale(cx).text("wb_title").to_string();
                    this.commit_whiteboard_via_picgo(target, alt, elements, outcome.extras, window, cx);
                } else {
                    let json = file::save_compact_with_extras(&elements, &outcome.extras, measure);
                    this.apply_whiteboard_result(target, WhiteboardWrite::InlineJson(json), window, cx);
                }
            },
        );
        self.set_whiteboard_target(recover);
    }

    /// 白板草稿：不属于任何文档的独立白板，单独画图、记临时草稿用。主页和文档页都能打开（顶栏按钮、命令面板），
    /// 画作存在应用数据目录里，关掉（包括切走、关窗）时有改动就自动保存，下次打开接着画。
    pub(in crate::workspace) fn open_scratch_whiteboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.whiteboard_editor.is_some() {
            return;
        }
        let path = scratch_board_path();
        if let (Some(autosave), Some(path)) = (ScratchAutosave::global(), path.as_deref()) {
            autosave.promote(path);
        }
        let saved = path.as_deref().and_then(|p| std::fs::read_to_string(p).ok());
        let (elements, extras) = match saved.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            None => (Vec::new(), SceneExtras::default()),
            Some(text) => match file::load(text) {
                Some(loaded) => (loaded.elements, loaded.extras),
                // 读不出来就不打开，免得空画布保存时把原来的草稿盖掉
                None => {
                    window.push_notification(Notification::warning(Self::locale(cx).text("wb_parse_failed")), cx);
                    return;
                }
            },
        };
        self.close_transient_overlays();
        let origin = WhiteboardReturn::Scratch { from_home: self.show_home };
        self.open_whiteboard_session_with(elements, extras, origin, window, cx, move |_, outcome, window, cx| {
            let (Some(elements), Some(path)) = (outcome.saved_elements, path) else {
                if let Some(autosave) = ScratchAutosave::global() {
                    autosave.clear();
                }
                return;
            };
            let json = file::save_with_extras(&elements, &outcome.extras, measure);
            let written = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| crate::storage::fileio::write_atomic(&path, json.as_bytes()));
            match written {
                Ok(()) => {
                    if let Some(autosave) = ScratchAutosave::global() {
                        autosave.clear();
                    }
                }
                // 自动保存的那份留着，下次打开还能找回来
                Err(err) => {
                    let msg = format!("{}: {err}", Self::locale(cx).text("wb_scratch_save_failed"));
                    window.push_notification(Notification::error(msg), cx);
                }
            }
        });
    }

    /// 打开指定内联 ```` ```excalidraw ```` 代码块的交互编辑器。
    /// 若代码块非空但 JSON 无法解析，拒绝进入编辑器并提示，防止空画布覆盖用户原数据。
    pub(in crate::workspace) fn open_whiteboard_block_editor(
        &mut self,
        block_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw_code = self.doc.blocks.iter().find_map(|b| match b {
            RichBlock::CodeBlock { id, code, .. } if *id == block_id => Some(code.clone()),
            _ => None,
        });
        let Some(code) = raw_code else {
            return;
        };
        let trimmed = code.trim();
        let (elements, extras) = if trimmed.is_empty() {
            (Vec::new(), SceneExtras::default())
        } else {
            let Some(loaded) = file::load(trimmed) else {
                window.push_notification(
                    Notification::warning(Self::locale(cx).text("wb_parse_failed")),
                    cx,
                );
                return;
            };
            (loaded.elements, loaded.extras)
        };
        let target = WhiteboardTarget::Block {
            tab_id: self.active_tab_id(),
            block_id,
        };
        let origin = WhiteboardReturn::Doc {
            tab_id: self.active_tab_id(),
            blocks: vec![block_id],
            new_after: None,
        };
        self.close_transient_overlays();
        let recover = target.clone();
        self.open_whiteboard_session_with(
            elements,
            extras,
            origin,
            window,
            cx,
            move |this, outcome, window, cx| {
                if let Some(elements) = outcome.saved_elements {
                    let compact = file::save_compact_with_extras(&elements, &outcome.extras, measure);
                    this.apply_whiteboard_result(
                        target,
                        WhiteboardWrite::InlineJson(compact),
                        window,
                        cx,
                    );
                }
            },
        );
        self.set_whiteboard_target(recover);
    }

    /// 打开含内嵌白板数据的 SVG 图片（本地相对路径或 PicGo 远程 URL）进行二次无损编辑。
    pub(in crate::workspace) fn open_excalidraw_svg_image_editor(
        &mut self,
        block_id: u64,
        alt: String,
        uri: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab_id();
        let base_dir = self.asset_base_dir();
        let local_path = image_cache::resolve_local_image_path(&uri, base_dir.as_deref());
        // 图床图片：卡片已经从同一张 SVG 里取过场景就直接用，免得每次点编辑都重新下载
        // （图床地址按上传时间命名、内容不变；本地文件仍每次重读，拿到磁盘上的最新内容）
        let known_scene = if local_path.is_none() {
            self.whiteboard_image_scene_source(&uri)
        } else {
            None
        };
        self.whiteboard_loading_gen = self.whiteboard_loading_gen.wrapping_add(1);
        let load_gen = self.whiteboard_loading_gen;
        let locale = Self::locale(cx);
        let needs_async_fetch = known_scene.is_none();
        if needs_async_fetch {
            let mut open = Spring::new(0.0, SPRING_ENTER);
            if cx.reduce_motion() {
                open.jump(1.0);
            } else {
                open.animate_to(1.0);
            }
            let title = if alt.trim().is_empty() {
                locale.text("wb_title").to_string()
            } else {
                alt.trim().to_string()
            };
            self.whiteboard_loading = Some(LoadingWhiteboard {
                seq: load_gen,
                title,
                open,
                closing: false,
            });
            cx.notify();
        }
        let uri_clone = uri.clone();
        cx.spawn_in(window, async move |this, cx| {
            let loaded: Result<file::Loaded, WbError> = cx
                .background_spawn(async move {
                    let scene = match known_scene {
                        Some(scene) => scene.to_string(),
                        None => {
                            let bytes = if let Some(path) = local_path.as_ref() {
                                std::fs::read(path)?
                            } else if image_cache::is_remote_uri(&image_cache::normalize_uri(&uri_clone)) {
                                // 先读图片缓存落在磁盘上的原文件，没有才联网下载（并写盘）
                                image_cache::read_source_bytes(&uri_clone, None).map_err(WbError::Network)?
                            } else {
                                return Err(WbError::FileNotFound);
                            };
                            svg_embed::extract_scene_json(&bytes).ok_or(WbError::NoEmbeddedScene)?
                        }
                    };
                    file::load(&scene).ok_or(WbError::InvalidData)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.whiteboard_loading_gen != load_gen {
                    return;
                }
                match loaded {
                    Ok(loaded) => {
                        let base_dir = this.asset_base_dir();
                        let local_target = image_cache::resolve_local_image_path(&uri, base_dir.as_deref());
                        let uri_for_save = uri.clone();
                        let target = WhiteboardTarget::Image {
                            tab_id,
                            block_id,
                            url: uri.clone(),
                        };
                        let alt_for_save = alt.clone();
                        let from_loading = this
                            .whiteboard_loading
                            .as_ref()
                            .is_some_and(|l| l.seq == load_gen && !l.closing);
                        let origin = WhiteboardReturn::Doc {
                            tab_id,
                            blocks: vec![block_id],
                            new_after: None,
                        };
                        let recover = target.clone();
                        this.open_whiteboard_session_internal(
                            loaded.elements,
                            loaded.extras,
                            origin,
                            from_loading,
                            window,
                            cx,
                            move |this, outcome, window, cx| {
                                let Some(elements) = outcome.saved_elements else {
                                    return;
                                };
                                if let Some(path) = local_target {
                                    this.save_local_excalidraw_svg(
                                        target,
                                        path,
                                        uri_for_save,
                                        elements,
                                        outcome.extras,
                                        window,
                                        cx,
                                    );
                                } else if this.is_picgo_upload_enabled() {
                                    this.commit_whiteboard_via_picgo(
                                        target,
                                        alt_for_save,
                                        elements,
                                        outcome.extras,
                                        window,
                                        cx,
                                    );
                                } else {
                                    // 无图床设备编辑远程图床白板：自动转为内联块保存，确保修改不丢失
                                    let compact =
                                        file::save_compact_with_extras(&elements, &outcome.extras, measure);
                                    this.apply_whiteboard_result(
                                        target,
                                        WhiteboardWrite::InlineJson(compact),
                                        window,
                                        cx,
                                    );
                                    window.push_notification(
                                        Notification::info(Self::locale(cx).text("wb_remote_saved_inline")),
                                        cx,
                                    );
                                }
                            },
                        );
                        this.set_whiteboard_target(recover);
                    }
                    Err(err) => {
                        this.cancel_whiteboard_loading(cx);
                        window.push_notification(
                            Notification::warning(format!(
                                "{}: {}",
                                locale.text("wb_open_failed"),
                                err.display(locale)
                            )),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// 拖入外部 `.excalidraw` 文件到编辑器时直接插入白板块。
    pub(in crate::workspace) fn import_excalidraw_file_into_doc(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cur_idx = self.current_block_index();
        let target = WhiteboardTarget::NewAfter {
            tab_id: self.active_tab_id(),
            after_block_id: self.doc.blocks.get(cur_idx).map(RichBlock::id),
        };
        cx.spawn_in(window, async move |this, cx| {
            let parsed = cx
                .background_spawn(async move {
                    let bytes = std::fs::read(&path).ok()?;
                    let text = if let Some(scene) = svg_embed::extract_scene_json(&bytes) {
                        scene
                    } else {
                        String::from_utf8(bytes).ok()?
                    };
                    let loaded = file::load(&text)?;
                    Some(file::save_compact_with_extras(
                        &loaded.elements,
                        &loaded.extras,
                        measure,
                    ))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                if let Some(compact) = parsed {
                    // 源码模式和新建白板一样，直接插在源码光标处
                    if this.active_tab_id() == target.tab_id()
                        && this.insert_source_snippet(&format!("\n```excalidraw\n{compact}\n```\n"), window, cx)
                    {
                        return;
                    }
                    this.apply_whiteboard_result(
                        target,
                        WhiteboardWrite::InlineJson(compact),
                        window,
                        cx,
                    );
                } else {
                    window.push_notification(
                        Notification::warning(locale.text("wb_open_failed")),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// 取消正在进行的远程/磁盘白板载入并让过渡层平滑淡出。
    pub(in crate::workspace) fn cancel_whiteboard_loading(&mut self, cx: &mut Context<Self>) {
        self.whiteboard_loading_gen = self.whiteboard_loading_gen.wrapping_add(1);
        if let Some(loading) = self.whiteboard_loading.as_mut()
            && !loading.closing
        {
            loading.closing = true;
            if cx.reduce_motion() {
                loading.open.jump(0.0);
            } else {
                loading.open.animate_to_with(0.0, SPRING_LEAVE);
            }
            cx.notify();
        }
    }

    /// 统一同步收尾入口：切标签、关标签、打开文件、切源码、去设置/主页、重载磁盘或关窗前调用，
    /// 立即同步取出白板结果并写回文档，然后销毁会话、回收 GPU 纹理。
    pub(in crate::workspace) fn close_whiteboard_editor_if_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_whiteboard_loading(cx);
        self.close_active_whiteboard_only(window, cx);
    }

    fn close_active_whiteboard_only(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 正在口述：先把已识别的文字写完
        if self.asr.target == DictationTarget::Whiteboard {
            self.finish_dictation_in_place(window, cx);
        }
        let Some(mut active) = self.whiteboard_editor.take() else {
            return;
        };
        let outcome = active.session.update(cx, |s, cx| s.take_outcome(cx));
        wb_platform::set_whiteboard_active(false);
        // 数据已经同步取出：画面留下来淡出（回到首页/设置时看不见，直接销毁）
        let shown = active.open.value();
        if !cx.reduce_motion() && !self.show_home && shown > 0.05 {
            if active.session.read(cx).focus_handle(cx).contains_focused(window, cx) {
                window.focus(&self.focus_handle, cx);
            }
            // 接着进场弹簧当前的位置和速度往回收，进场没走完就关也不会跳
            let mut fade = active.open;
            fade.animate_to_with(0.0, SPRING_LEAVE);
            self.drop_leaving_whiteboard(window);
            self.whiteboard_leaving = Some(LeavingWhiteboard {
                session: active.session,
                fade,
            });
        } else {
            drop(active.session);
            image_cache::drain_dropped_images(window);
        }
        if let (Some(on_done), Some(outcome)) = (active.on_done.take(), outcome) {
            let open_settings = outcome.open_font_settings;
            self.whiteboard_last_write = None;
            let changed = outcome.saved_elements.is_some();
            on_done(self, outcome, window, cx);
            // 放弃了修改：恢复数据里的画作也不要了。文档有别的未保存修改时下个周期会用正文盖掉它；
            // 改过的画作写进本地图片文件时，等写成了再删（见 `save_local_excalidraw_svg`）
            if active.recovery_written && !changed && !self.doc.dirty {
                self.discard_recovery();
            }
            if open_settings {
                // 记下回来的路：刚写回的块排在最前（新建的白板写回后才有块 ID）
                let mut origin = active.origin;
                if let (WhiteboardReturn::Doc { tab_id, blocks, .. }, Some((tab, block))) =
                    (&mut origin, self.whiteboard_last_write.take())
                    && *tab_id == tab
                    && !blocks.contains(&block)
                {
                    blocks.insert(0, block);
                }
                self.open_settings_page(Some(SettingsPage::Editor), window, cx);
                self.whiteboard_return = Some(origin);
                // 手写字体在「编辑器」页最后一节，直接滚过去
                self.home.settings_scroll.scroll_to_bottom();
            }
        }
        cx.notify();
    }

    /// 设置中心「返回白板」：回到原来的标签（或主页），重新打开刚才那块白板。
    pub(in crate::workspace) fn return_to_whiteboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ret) = self.whiteboard_return.take() else {
            return;
        };
        match ret {
            WhiteboardReturn::Scratch { from_home } => {
                if from_home || self.tabs.is_empty() {
                    self.close_settings_page(cx);
                } else {
                    self.toggle_home_page(false, window, cx);
                }
                self.open_scratch_whiteboard(window, cx);
            }
            WhiteboardReturn::Doc { tab_id, blocks, new_after } => {
                let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id) else {
                    self.close_settings_page(cx);
                    window.push_notification(
                        Notification::info(Self::locale(cx).text("wb_return_doc_closed")),
                        cx,
                    );
                    return;
                };
                self.toggle_home_page(false, window, cx);
                if ix != self.active_tab {
                    self.switch_tab(ix, window, cx);
                }
                self.reopen_whiteboard_from(&blocks, new_after, window, cx);
            }
        }
        cx.notify();
    }

    /// 按候选块 ID 找回白板并打开：内联白板块直接编辑，白板图片走图片编辑；
    /// 都找不到时，新建的白板在原处再新建一块，其余只滚到原位置附近。
    fn reopen_whiteboard_from(
        &mut self,
        blocks: &[u64],
        new_after: Option<Option<u64>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for &id in blocks {
            let Some(idx) = self.doc.blocks.iter().position(|b| b.id() == id) else {
                continue;
            };
            match &self.doc.blocks[idx] {
                block @ RichBlock::CodeBlock { .. } if block.is_whiteboard() => {
                    self.scroll_to_block_top(LeafAddr::Block(idx), true);
                    self.open_whiteboard_block_editor(id, window, cx);
                    return;
                }
                RichBlock::Paragraph { content, .. } => {
                    if let Some((alt, url)) = content.sole_image() {
                        let (alt, url) = (alt.to_string(), url.to_string());
                        self.scroll_to_block_top(LeafAddr::Block(idx), true);
                        self.open_excalidraw_svg_image_editor(id, alt, url, window, cx);
                        return;
                    }
                }
                _ => {}
            }
        }
        if let Some(after) = new_after {
            // 新建后还没画就去下载字体的白板：回到原插入点再新建一块
            if let Some(idx) = after.and_then(|id| self.doc.blocks.iter().position(|b| b.id() == id)) {
                self.place_caret(LeafAddr::Block(idx), Caret::new(0), false);
                self.scroll_to_block_top(LeafAddr::Block(idx), true);
            }
            self.insert_whiteboard(window, cx);
            return;
        }
        window.push_notification(
            Notification::info(Self::locale(cx).text("wb_return_board_missing")),
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn open_whiteboard_session_with<F>(
        &mut self,
        initial_elements: Vec<Element>,
        extras: SceneExtras,
        origin: WhiteboardReturn,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_done: F,
    ) where
        F: FnOnce(&mut Self, SessionOutcome, &mut Window, &mut Context<Self>) + 'static,
    {
        self.cancel_whiteboard_loading(cx);
        self.open_whiteboard_session_internal(initial_elements, extras, origin, false, window, cx, on_done);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_whiteboard_session_internal<F>(
        &mut self,
        initial_elements: Vec<Element>,
        extras: SceneExtras,
        origin: WhiteboardReturn,
        from_loading: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_done: F,
    ) where
        F: FnOnce(&mut Self, SessionOutcome, &mut Window, &mut Context<Self>) + 'static,
    {
        let hidden = extras.passthrough.len();
        if hidden > 0 {
            let message = Self::locale(cx).format("wb_elements_hidden", "count", &hidden);
            window.push_notification(Notification::info(message), cx);
        }
        // 打开新会话前确保前一个会话已同步落盘收尾，还在淡出的旧画面直接撤掉
        self.close_active_whiteboard_only(window, cx);
        self.drop_leaving_whiteboard(window);
        let weak = cx.entity().downgrade();
        let default_dir = self.whiteboard_default_dir();
        let session = cx.new(|cx| {
            WhiteboardSession::new(
                initial_elements,
                extras,
                default_dir,
                Box::new(move |window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        let open_settings = this
                            .whiteboard_editor
                            .as_ref()
                            .is_some();
                        this.close_whiteboard_editor_if_open(window, cx);
                        if open_settings && !this.show_home {
                            window.focus(&this.focus_handle, cx);
                        }
                    });
                }),
                window,
                cx,
            )
        });
        let weak = cx.entity().downgrade();
        session.update(cx, |session, _| {
            session.set_voice_toggle(move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.toggle_dictation(window, cx));
            });
        });
        // 先以透明度 0 挂上去让会话画出第一帧，画好后再起跳（见 render_whiteboard_layers）
        let mut open = Spring::new(0.0, SPRING_ENTER);
        let reduce = cx.reduce_motion();
        if reduce {
            open.jump(1.0);
            if from_loading {
                self.whiteboard_loading = None;
            }
        }
        self.whiteboard_editor = Some(ActiveWhiteboard {
            session,
            on_done: Some(Box::new(on_done)),
            open,
            started: reduce,
            from_loading,
            origin,
            target: None,
            recovery_written: false,
        });
        cx.notify();
    }

    /// 当前标签的文档里正打开着的白板，和它是哪一块（还没写进文档的新白板没有）
    pub(in crate::workspace) fn open_whiteboard(&self) -> Option<(Entity<WhiteboardSession>, Option<u64>)> {
        let active = self.whiteboard_editor.as_ref()?;
        let target = active.target.as_ref().filter(|target| target.tab_id() == self.active_tab_id())?;
        let block = match target {
            WhiteboardTarget::Block { block_id, .. } => Some(*block_id),
            WhiteboardTarget::NewAfter { .. } | WhiteboardTarget::Image { .. } => None,
        };
        Some((active.session.clone(), block))
    }

    fn set_whiteboard_target(&mut self, target: WhiteboardTarget) {
        if let Some(active) = &mut self.whiteboard_editor {
            active.target = Some(target);
        }
    }

    /// 画作已经写进图片文件：文档本身没有未保存的修改时，恢复数据里那份就不需要了
    fn drop_clean_tab_recovery(&mut self, tab_id: u64) {
        let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return;
        };
        if self.tab_doc(ix).dirty {
            return;
        }
        if ix == self.active_tab {
            // 又打开了白板接着画：恢复数据现在归它管
            if !self.whiteboard_editor.as_ref().is_some_and(|a| a.recovery_written) {
                self.discard_recovery();
            }
        } else if let Some(path) = self.tab_doc(ix).file_path.as_deref() {
            crate::storage::clear_recovery_for(Some(&path.to_string_lossy()));
            self.tabs[ix].forget_recovery();
        }
    }

    /// 白板画到一半也写进恢复数据：文档里的白板按写回时的样子放进正文，白板草稿单独存一份。
    /// 返回当前标签的恢复数据是不是归这块白板管（是的话不能再用不含画作的正文盖掉）
    pub(in crate::workspace) fn autosave_whiteboard(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(active) = &self.whiteboard_editor else {
            return false;
        };
        let scratch = matches!(active.origin, WhiteboardReturn::Scratch { .. });
        let session = active.session.clone();
        let target = active.target.clone().filter(|t| t.tab_id() == self.active_tab_id());
        if !scratch && target.is_none() {
            return false;
        }
        let Some((elements, extras)) = session.update(cx, |s, _| s.autosave_snapshot()) else {
            return self.whiteboard_editor.as_ref().is_some_and(|a| a.recovery_written);
        };
        let Some(target) = target else {
            if let Some(autosave) = ScratchAutosave::global() {
                let epoch = autosave.epoch();
                cx.background_spawn(async move {
                    let json = file::save_with_extras(&elements, &extras, measure);
                    let _ = autosave.write(epoch, &json);
                })
                .detach();
            }
            return false;
        };
        self.sync_source_into_doc(cx);
        let mut doc = self.doc.copy_without_history();
        let mut data = self.recovery_data_with(String::new());
        let epoch = crate::storage::reserve_recovery_write(data.storage_key());
        // 白板关掉以后，正文要重新写一次恢复数据
        self.last_recovery_hash = None;
        self.last_recovery_rev = None;
        if let Some(active) = &mut self.whiteboard_editor {
            active.recovery_written = true;
        }
        cx.background_spawn(async move {
            let json = file::save_compact_with_extras(&elements, &extras, measure);
            apply_write_to_doc(&mut doc, &target, WhiteboardWrite::InlineJson(json));
            data.content = doc.to_markdown();
            let _ = crate::storage::save_recovery_reserved(&data, epoch);
        })
        .detach();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::save::relocate_uploaded_block;
    use crate::markdown::richtext::{RichDoc, WhiteboardUploadFinish};

    #[test]
    fn missing_target_block_falls_back_to_document_end_without_losing_data() {
        let mut doc = RichDoc::from_markdown("# Hello\n\nParagraph\n", None);
        let target = WhiteboardTarget::Block {
            tab_id: 1,
            block_id: 999_999,
        };
        let json = crate::whiteboard::empty_board_json();
        let (idx, fallback) = apply_write_to_doc(&mut doc, &target, WhiteboardWrite::InlineJson(json.clone()));
        assert!(fallback);
        assert_eq!(idx, doc.blocks.len() - 1);
        assert!(matches!(&doc.blocks[idx], RichBlock::CodeBlock { code, .. } if *code == json));
    }

    #[test]
    fn scratch_autosave_survives_a_crash_but_not_a_normal_close() {
        let dir = std::env::temp_dir().join(format!("plume-scratch-autosave-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let board = dir.join("scratch.excalidraw");
        let autosave = ScratchAutosave::new(&board);
        assert_ne!(autosave.path, board);
        std::fs::write(&board, "old").unwrap();
        let json = crate::whiteboard::empty_board_json();
        let epoch = autosave.epoch();
        autosave.write(epoch, &json).unwrap();
        // 没有正常关闭：下次打开时转正
        autosave.promote(&board);
        assert_eq!(std::fs::read_to_string(&board).unwrap(), json);
        assert!(!autosave.path.exists());
        // 正常关闭后，迟到的那次写入不落盘
        autosave.clear();
        autosave.write(epoch, &json).unwrap();
        assert!(!autosave.path.exists());
        // 写坏的不转正
        std::fs::write(&autosave.path, "{").unwrap();
        autosave.promote(&board);
        assert_eq!(std::fs::read_to_string(&board).unwrap(), json);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn upload_finish_updates_original_image_in_mixed_paragraph_and_drops_inline_block() {
        let old = "https://ex/wb1.svg";
        let mut doc = RichDoc::from_markdown("![a](https://ex/a.png) ![wb](https://ex/wb1.svg)\n", None);
        let img_block = doc.blocks[0].id();
        let target = WhiteboardTarget::Image {
            tab_id: 1,
            block_id: img_block,
            url: old.into(),
        };
        let json = crate::whiteboard::empty_board_json();
        let (idx, _) = apply_write_to_doc(&mut doc, &target, WhiteboardWrite::InlineJson(json.clone()));
        let pending = doc.blocks[idx].id();
        let finish =
            doc.finish_whiteboard_upload(pending, &json, Some((img_block, old)), "wb", "https://ex/wb2.svg");
        assert_eq!(finish, WhiteboardUploadFinish::ImageUpdated);
        assert_eq!(doc.blocks.len(), 1);
        let md = doc.to_markdown();
        assert!(md.contains("https://ex/a.png"));
        assert!(md.contains("https://ex/wb2.svg"));
        assert!(!md.contains("wb1.svg"));
        // 单步撤销回到内联块状态
        assert!(doc.undo().is_some());
        assert!(doc.blocks.iter().any(RichBlock::is_whiteboard));
    }

    #[test]
    fn uploaded_board_is_found_again_after_the_source_was_reparsed() {
        let json = crate::whiteboard::empty_board_json();
        let src = format!("x\n\n```excalidraw\n{json}\n```\n");
        let before = RichDoc::from_markdown(&src, None);
        let id = before.blocks[1].id();
        assert_eq!(relocate_uploaded_block(&before, id, &json), id);
        let after = RichDoc::from_markdown(&format!("typed {src}"), None);
        assert_eq!(relocate_uploaded_block(&after, id, &json), after.blocks[1].id());
        let twice = RichDoc::from_markdown(&format!("{src}\n{src}"), None);
        assert_eq!(relocate_uploaded_block(&twice, id, &json), id);
    }

    #[test]
    fn upload_finish_replaces_inline_block_and_skips_when_edited_meanwhile() {
        let mut doc = RichDoc::from_markdown("# Title\n\nBody paragraph\n", None);
        let after_id = doc.blocks[1].id();
        let target = WhiteboardTarget::NewAfter {
            tab_id: 1,
            after_block_id: Some(after_id),
        };
        let json = crate::whiteboard::empty_board_json();
        let (idx, _) = apply_write_to_doc(&mut doc, &target, WhiteboardWrite::InlineJson(json.clone()));
        let pending = doc.blocks[idx].id();
        assert!(doc.dirty);

        // 上传期间内联块被改过：不覆盖
        let mut edited = doc.clone();
        assert!(edited.update_code_block_by_id(pending, "{\"type\":\"excalidraw\",\"elements\":[]}".into()));
        assert_eq!(
            edited.finish_whiteboard_upload(pending, &json, None, "Whiteboard", "https://cdn/x.svg"),
            WhiteboardUploadFinish::Superseded
        );
        assert!(!edited.to_markdown().contains("https://cdn/x.svg"));

        assert_eq!(
            doc.finish_whiteboard_upload(pending, &json, None, "Whiteboard", "https://cdn/x.svg"),
            WhiteboardUploadFinish::Replaced
        );
        let md = doc.to_markdown();
        assert!(md.contains("![Whiteboard](https://cdn/x.svg)"));
        assert!(!doc.blocks.iter().any(RichBlock::is_whiteboard));
    }

    #[test]
    fn non_active_tab_doc_receives_write_without_touching_active_doc() {
        let mut active_doc = RichDoc::from_markdown("# Active\n", None);
        let mut bg_doc = RichDoc::from_markdown("# Background\n\n```excalidraw\n{}\n```\n", None);
        let bg_block_id = bg_doc.blocks[1].id();
        let target = WhiteboardTarget::Block {
            tab_id: 2,
            block_id: bg_block_id,
        };
        let json = crate::whiteboard::empty_board_json();
        let (_, fallback) = apply_write_to_doc(&mut bg_doc, &target, WhiteboardWrite::InlineJson(json.clone()));
        assert!(!fallback);
        assert!(bg_doc.dirty);
        assert!(!active_doc.dirty);
        assert!(matches!(&bg_doc.blocks[1], RichBlock::CodeBlock { code, .. } if *code == json));
        let _ = &mut active_doc;
    }

    #[test]
    fn remote_image_fallback_replaces_standalone_paragraph_or_inserts_after_mixed_paragraph() {
        let json = crate::whiteboard::empty_board_json();

        // 独立图片段落：整块替换为内联白板块，不残留旧图链接
        let mut standalone = RichDoc::from_markdown(
            "# Doc\n\n![wb](https://cdn.example.com/wb.excalidraw.svg)\n",
            None,
        );
        let img_block_id = standalone.blocks[1].id();
        let target = WhiteboardTarget::Image {
            tab_id: 1,
            block_id: img_block_id,
            url: "https://cdn.example.com/wb.excalidraw.svg".into(),
        };
        let (idx, fallback) =
            apply_write_to_doc(&mut standalone, &target, WhiteboardWrite::InlineJson(json.clone()));
        assert!(!fallback);
        assert_eq!(idx, 1);
        assert_eq!(standalone.blocks.len(), 2);
        assert!(!standalone.to_markdown().contains("cdn.example.com"));
        assert!(standalone.blocks[1].is_whiteboard());
        assert!(standalone.undo().is_some());
        assert!(standalone.to_markdown().contains("cdn.example.com"));

        // 含其它文字的段落：保留原段落，把白板块插到后面
        let mut mixed = RichDoc::from_markdown(
            "See diagram: ![wb](https://cdn.example.com/wb.excalidraw.svg)\n",
            None,
        );
        let mixed_id = mixed.blocks[0].id();
        let target2 = WhiteboardTarget::Image {
            tab_id: 1,
            block_id: mixed_id,
            url: "https://cdn.example.com/wb.excalidraw.svg".into(),
        };
        let (idx2, fallback2) =
            apply_write_to_doc(&mut mixed, &target2, WhiteboardWrite::InlineJson(json));
        assert!(!fallback2);
        assert_eq!(idx2, 1);
        assert_eq!(mixed.blocks.len(), 2);
        assert!(mixed.to_markdown().contains("See diagram:"));
        assert!(mixed.blocks[1].is_whiteboard());
    }
}
