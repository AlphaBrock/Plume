//! 工作区白板操作协调：
//! - 写回目标全部使用稳定 ID（`tab_id` + `block_id` / `old_url`），绝不依赖会漂移的数组下标；
//! - 所有离开/切换路径共用统一同步收尾入口 `close_whiteboard_editor_if_open`，保证切标签/关窗/切源码不丢修改；
//! - 插入新建白板按 PicGo 配置自动路由（已开启图床上传 → 先同步写入内联块，再后台上传官方 `.excalidraw.svg`，成功后按块 ID 换成图片链接；
//!   未开启 → 内联 JSON）。先写内联保证文档立即变脏，关窗/关标签/磁盘重载的未保存保护全部生效，上传途中退出也不丢画作；
//! - 解析失败拒绝覆盖原块；目标块被删除时兜底插到该文档末尾并提示，绝不静默丢弃。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::button::Button;
use gpui_kit::component::{Icon, Sizable, WindowExt, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::component::notification::Notification;
use gpui_kit::{
    AnyElement, Context, Entity, Focusable as _, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Styled, Window, div, px,
};

use crate::markdown::richtext::{LeafAddr, RichBlock, RichDoc, WhiteboardUploadFinish};
use crate::media::{image_cache, picgo, whiteboard_engine};
use crate::storage::ImageInsertAction;
use crate::whiteboard::WbError;
use crate::whiteboard::codec::file::{self, SceneExtras};
use crate::whiteboard::codec::svg_embed;
use crate::whiteboard::core::model::Element;
use crate::whiteboard::platform as wb_platform;
use crate::whiteboard::render::measure;
use crate::whiteboard::session::{SessionOutcome, WhiteboardSession};
use crate::ui::motion::{SPRING_ENTER, SPRING_LEAVE, Spring};
use crate::ui::theme;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, SettingsPage};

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

/// 进场时编辑层从下方这么远弹上来（只平移不改尺寸：画布按尺寸缓存位图，改尺寸会每帧重画）
const WB_SLIDE_PX: f32 = 22.0;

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

/// 稳定的白板写回目标（全部使用稳定 ID，不依赖可能漂移的块下标或图片序号）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::workspace) enum WhiteboardTarget {
    NewAfter {
        tab_id: u64,
        after_block_id: Option<u64>,
    },
    Block {
        tab_id: u64,
        block_id: u64,
    },
    Image {
        tab_id: u64,
        block_id: u64,
        url: String,
    },
}

impl WhiteboardTarget {
    fn tab_id(&self) -> u64 {
        match self {
            Self::NewAfter { tab_id, .. }
            | Self::Block { tab_id, .. }
            | Self::Image { tab_id, .. } => *tab_id,
        }
    }
}

/// 写回文档的载荷形态（图片链接只在图床上传完成后经 [`RichDoc::finish_whiteboard_upload`] 写入）。
#[derive(Clone, Debug)]
pub(in crate::workspace) enum WhiteboardWrite {
    InlineJson(String),
}

/// 正在后台上传图床的白板：先行写入的内联块（稳定 ID + 写入时的内容）及上传成功后要更新的原图片。
struct PendingWhiteboardUpload {
    tab_id: u64,
    block_id: u64,
    code: String,
    original_image: Option<(u64, String)>,
    alt: String,
}

/// 纯文档层写回：返回 `(最终块下标, 是否因目标缺失而兜底追加到文末)`。
pub(in crate::workspace) fn apply_write_to_doc(
    doc: &mut RichDoc,
    target: &WhiteboardTarget,
    write: WhiteboardWrite,
) -> (usize, bool) {
    match (target, write) {
        (WhiteboardTarget::NewAfter { after_block_id, .. }, WhiteboardWrite::InlineJson(json)) => {
            doc.insert_whiteboard_block_after_id(*after_block_id, json)
        }
        (WhiteboardTarget::Block { block_id, .. }, WhiteboardWrite::InlineJson(json)) => {
            if doc.update_code_block_by_id(*block_id, json.clone()) {
                let idx = doc
                    .blocks
                    .iter()
                    .position(|b| b.id() == *block_id)
                    .unwrap_or_else(|| doc.blocks.len().saturating_sub(1));
                (idx, false)
            } else {
                (doc.append_whiteboard_block(json), true)
            }
        }
        (
            WhiteboardTarget::Image {
                block_id,
                url: old_url,
                ..
            },
            WhiteboardWrite::InlineJson(json),
        ) => doc.replace_standalone_image_with_whiteboard(*block_id, old_url, json),
    }
}

/// 上传期间文档可能被重新解析过（源码模式打字），块 ID 全换了：按内容找回那块白板。
/// 内容相同的白板不止一块时分不清是哪块，仍返回原 ID，由调用方按“内容已变”处理。
fn relocate_uploaded_block(doc: &RichDoc, block_id: u64, code: &str) -> u64 {
    if doc.blocks.iter().any(|b| b.id() == block_id) {
        return block_id;
    }
    let mut same = doc.blocks.iter().filter(|b| {
        matches!(b, RichBlock::CodeBlock { code: c, .. } if b.is_whiteboard() && c.trim() == code.trim())
    });
    match (same.next(), same.next()) {
        (Some(only), None) => only.id(),
        _ => block_id,
    }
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

    /// 统一写回入口：按 `target.tab_id` 找目标文档（支持后台标签），按稳定 ID 写入，
    /// 目标不存在时兜底插到文末并提示，绝不静默丢弃。返回最终写入的 `(tab_id, block_id)`。
    pub(in crate::workspace) fn apply_whiteboard_result(
        &mut self,
        target: WhiteboardTarget,
        write: WhiteboardWrite,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(u64, u64)> {
        let place_caret_after_card = matches!(write, WhiteboardWrite::InlineJson(_))
            && !matches!(target, WhiteboardTarget::Block { .. });
        let target_tab_id = target.tab_id();
        // 源码模式下刚打的字可能还没解析进文档：先同步，免得写回后用旧文档盖掉源码编辑器
        self.sync_source_into_doc(cx);
        let (is_active, written_tab, written_block, inserted_idx, fallback_end) =
            if let Some((is_active, doc)) = self.tab_doc_mut_by_id(target_tab_id) {
                let (idx, fb) = apply_write_to_doc(doc, &target, write);
                let block_id = doc.blocks.get(idx).map(RichBlock::id);
                let caret_idx = if place_caret_after_card {
                    doc.ensure_paragraph_after(idx)
                } else {
                    idx
                };
                (is_active, target_tab_id, block_id, caret_idx, fb)
            } else {
                // 目标标签已被关闭：回退追加到当前活动文档末尾，绝不丢弃用户画作
                let active_tab_id = self.active_tab_id();
                let fallback_target = WhiteboardTarget::NewAfter {
                    tab_id: active_tab_id,
                    after_block_id: None,
                };
                let (idx, _) = apply_write_to_doc(&mut self.doc, &fallback_target, write);
                let block_id = self.doc.blocks.get(idx).map(RichBlock::id);
                let caret_idx = if place_caret_after_card {
                    self.doc.ensure_paragraph_after(idx)
                } else {
                    idx
                };
                (true, active_tab_id, block_id, caret_idx, true)
            };

        if is_active {
            if place_caret_after_card
                && self
                    .doc
                    .blocks
                    .get(inserted_idx)
                    .is_some_and(|b| !b.is_card_block())
            {
                self.place_caret(LeafAddr::Block(inserted_idx), Caret::new(0), false);
            }
            if self.mode != EditorViewMode::Wysiwyg {
                self.sync_source_editor_from_doc(false, window, cx);
            }
        }
        if fallback_end {
            window.push_notification(
                Notification::info(Self::locale(cx).text("wb_target_missing")),
                cx,
            );
        }
        cx.notify();
        let written = written_block.map(|block_id| (written_tab, block_id));
        if written.is_some() {
            self.whiteboard_last_write = written;
        }
        written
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

    /// 一键将现有内联 ```` ```excalidraw ```` 块导出官方 `.excalidraw.svg` 并通过 PicGo 上传转为跨设备可阅读图片链接。
    pub(in crate::workspace) fn upload_whiteboard_block_to_picgo(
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
        let Some(loaded) = file::load(code.trim()) else {
            window.push_notification(
                Notification::warning(Self::locale(cx).text("wb_parse_failed")),
                cx,
            );
            return;
        };
        if loaded.elements.is_empty() {
            return;
        }
        let pending = PendingWhiteboardUpload {
            tab_id: self.active_tab_id(),
            block_id,
            code,
            original_image: None,
            alt: Self::locale(cx).text("wb_title").to_string(),
        };
        self.spawn_whiteboard_upload(pending, loaded.elements, loaded.extras, window, cx);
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

    fn drop_leaving_whiteboard(&mut self, window: &mut Window) {
        if let Some(leaving) = self.whiteboard_leaving.take() {
            drop(leaving.session);
            image_cache::drain_dropped_images(window);
            // D3D 的纹理要过几次呈现才真正归还，补画几帧（与图片查看器共用计数）
            self.image_viewer_flush_frames = 8;
            window.request_animation_frame();
        }
    }

    /// 编辑层（含正在淡出的旧层）：铺在编辑区卡片上，按进度淡入并从下方滑上来
    pub(in crate::workspace) fn render_whiteboard_layers(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut layers = Vec::new();
        if let Some(leaving) = &mut self.whiteboard_leaving {
            leaving.fade.on_frame_render();
        }
        if let Some(leaving) = &self.whiteboard_leaving
            && (self.show_home || !leaving.fade.is_moving())
        {
            self.drop_leaving_whiteboard(window);
        }
        if let Some(leaving) = &self.whiteboard_leaving {
            window.request_animation_frame();
            // 退场层只剩画面：盖一层吃掉鼠标，不会再触发会话里的任何操作
            let cover = div()
                .id("whiteboard-leaving-cover")
                .absolute()
                .inset_0()
                .occlude();
            layers.push(self.whiteboard_layer(
                "whiteboard-session-leaving",
                leaving.session.clone(),
                leaving.fade.value(),
                false,
                Some(cover.into_any_element()),
                cx,
            ));
        }
        let mut handoff_loading = false;
        if let Some(active) = self.whiteboard_editor.as_mut() {
            if !active.started {
                // 首帧（整张光栅化）可能要几百毫秒：画完之前保持透明，画完再起跳，动画完整可见
                if active.session.read(cx).first_frame_ready() {
                    active.started = true;
                    active.open.animate_to(1.0);
                    handoff_loading = active.from_loading;
                }
                window.request_animation_frame();
            } else {
                if active.from_loading
                    && self.whiteboard_loading.as_ref().is_some_and(|l| !l.closing)
                {
                    handoff_loading = true;
                }
                active.open.on_frame_render();
                if active.open.is_moving() {
                    window.request_animation_frame();
                }
            }
        }
        if handoff_loading
            && let Some(loading) = self.whiteboard_loading.as_mut()
            && !loading.closing
        {
            loading.closing = true;
            if cx.reduce_motion() {
                loading.open.jump(0.0);
            } else {
                loading.open.animate_to_with(0.0, SPRING_LEAVE);
            }
        }
        if let Some(loading) = &self.whiteboard_loading
            && (self.show_home || (loading.closing && !loading.open.is_moving()))
        {
            self.whiteboard_loading = None;
        }
        if let Some(loading) = &self.whiteboard_loading {
            if loading.open.is_moving() {
                window.request_animation_frame();
            }
            layers.push(self.whiteboard_loading_layer(loading, cx));
        }
        if let Some(active) = &self.whiteboard_editor {
            layers.push(self.whiteboard_layer(
                "whiteboard-session-layer",
                active.session.clone(),
                active.open.value(),
                active.from_loading,
                None,
                cx,
            ));
        }
        layers
    }

    fn whiteboard_loading_layer(
        &self,
        loading: &LoadingWhiteboard,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = theme::palette(cx);
        let locale = Self::locale(cx);
        let t = loading.open.value().clamp(-0.1, 1.1);
        let root = self.workspace_root_bounds.get();
        let area = if self.show_home {
            self.body_area_bounds.get()
        } else {
            self.editor_area_bounds.get()
        };
        let has_area = area.size.width > px(1.) && area.size.height > px(1.);
        let slide = if loading.closing {
            px(0.)
        } else {
            px(WB_SLIDE_PX * (1.0 - t))
        };
        let framed = !self.chrome_hidden() || self.show_home;
        let card = div()
            .id(("whiteboard-loading-layer", loading.seq))
            .absolute()
            .when(framed, |d| {
                d.rounded(px(theme::PANEL_RADIUS))
                    .border_1()
                    .border_color(pal.panel_border)
            })
            .overflow_hidden()
            .bg(pal.paper_bg)
            .opacity(t.clamp(0.0, 1.0))
            .when(!loading.closing, |d| {
                d.occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            })
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .items_center()
                    .gap(px(14.))
                    .px(px(28.))
                    .py(px(24.))
                    .rounded(px(14.))
                    .bg(pal.card_surface)
                    .border_1()
                    .border_color(pal.subtle_border)
                    .shadow(theme::card_shadow(cx))
                    .child(
                        gpui_kit::component::spinner::Spinner::new()
                            .icon(Icon::default().path("icons/loader-circle.svg"))
                            .with_size(gpui_kit::component::Size::Size(px(22.)))
                            .color(pal.accent)
                            .ease(gpui_kit::linear),
                    )
                    .child(
                        v_flex()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                div()
                                    .max_w(px(320.))
                                    .truncate()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(pal.text)
                                    .child(loading.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(pal.text_muted)
                                    .child(locale.text("wb_loading")),
                            ),
                    )
                    .when(!loading.closing, |d| {
                        d.child(
                            h_flex().pt(px(2.)).child(
                                Button::new(("wb-loading-cancel", loading.seq))
                                    .outline()
                                    .small()
                                    .label(locale.text("cancel"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.cancel_whiteboard_loading(cx);
                                        window.focus(&this.focus_handle, cx);
                                    })),
                            ),
                        )
                    }),
            );
        if has_area {
            card.left(area.origin.x - root.origin.x)
                .top(area.origin.y - root.origin.y + slide)
                .w(area.size.width)
                .h(area.size.height)
        } else {
            card.inset_0().mt(slide)
        }
        .into_any_element()
    }

    fn whiteboard_layer(
        &self,
        id: &'static str,
        session: Entity<WhiteboardSession>,
        t: f32,
        crossfade_only: bool,
        cover: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pal = theme::palette(cx);
        // 位移跟着弹簧走（冲过头时略高一点再落回），透明度只在 0..1 之间；
        // 从加载过渡层原地交接时只做平滑交叉淡入，不再重复上移
        let t = t.clamp(-0.1, 1.1);
        let root = self.workspace_root_bounds.get();
        // 文档页铺在编辑区上（侧栏收起时编辑卡片能占的区域）；主页上打开的白板草稿铺满主页内容区
        let area = if self.show_home { self.body_area_bounds.get() } else { self.editor_area_bounds.get() };
        let has_area = area.size.width > px(1.) && area.size.height > px(1.);
        let slide = if crossfade_only {
            px(0.)
        } else {
            px(WB_SLIDE_PX * (1.0 - t))
        };
        // 专注模式下编辑区铺满窗口、没有圆角边框，编辑层跟着一样
        let framed = !self.chrome_hidden() || self.show_home;
        let layer = div()
            .id(id)
            .absolute()
            .when(framed, |d| {
                d.rounded(px(theme::PANEL_RADIUS)).border_1().border_color(pal.panel_border)
            })
            .overflow_hidden()
            .occlude()
            .opacity(t.clamp(0.0, 1.0))
            .child(session)
            .children(cover);
        if has_area {
            layer
                .left(area.origin.x - root.origin.x)
                .top(area.origin.y - root.origin.y + slide)
                .w(area.size.width)
                .h(area.size.height)
        } else {
            layer.inset_0().mt(slide)
        }
        .into_any_element()
    }

    /// 图床模式保存：先同步写入内联块（文档立即变脏，未保存保护全部生效；上传失败时它就是降级结果），
    /// 再后台上传，成功后按块 ID 换成图片链接。`Image` 目标会先替换/紧随原图片写入内联块。
    fn commit_whiteboard_via_picgo(
        &mut self,
        target: WhiteboardTarget,
        alt: String,
        elements: Vec<Element>,
        extras: SceneExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let compact = file::save_compact_with_extras(&elements, &extras, measure);
        let original_image = match &target {
            WhiteboardTarget::Image { block_id, url, .. } => Some((*block_id, url.clone())),
            _ => None,
        };
        let Some((tab_id, block_id)) = self.apply_whiteboard_result(
            target,
            WhiteboardWrite::InlineJson(compact.clone()),
            window,
            cx,
        ) else {
            return;
        };
        let pending = PendingWhiteboardUpload {
            tab_id,
            block_id,
            code: compact,
            original_image,
            alt,
        };
        self.spawn_whiteboard_upload(pending, elements, extras, window, cx);
    }

    /// 后台上传白板到图床；上传期间目标标签不参与休眠（休眠会重建块 ID，导致结果找不到内联块）。
    fn spawn_whiteboard_upload(
        &mut self,
        pending: PendingWhiteboardUpload,
        elements: Vec<Element>,
        extras: SceneExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        let picgo_path = self.prefs.picgo_path.clone();
        *self.whiteboard_upload_tabs.entry(pending.tab_id).or_default() += 1;
        window.push_notification(Notification::info(locale.text("wb_uploading_picgo")), cx);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    upload_elements_as_excalidraw_svg(&picgo_path, &elements, &extras)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.release_whiteboard_upload_pin(pending.tab_id);
                match outcome {
                    Ok((url, pre_cached)) => {
                        if let Some(cached) = pre_cached {
                            image_cache::seed_cached_image(&url, this.asset_base_dir().as_deref(), cached);
                        }
                        this.finish_whiteboard_upload(pending, url, window, cx);
                    }
                    Err(err) => {
                        // 内联块早已写入，画作不会丢失
                        let locale = Self::locale(cx);
                        let reason = err.display(locale);
                        let msg = locale.format("wb_upload_fallback", "reason", &reason);
                        window.push_notification(Notification::warning(msg), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn release_whiteboard_upload_pin(&mut self, tab_id: u64) {
        if let Some(count) = self.whiteboard_upload_tabs.get_mut(&tab_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.whiteboard_upload_tabs.remove(&tab_id);
            }
        }
    }

    /// 上传成功：仅当内联块仍在且内容未变时换成图片链接；否则保留内联版本并提示。
    fn finish_whiteboard_upload(
        &mut self,
        mut pending: PendingWhiteboardUpload,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 源码模式下刚打的字可能还没解析进文档：先同步，免得写回后用旧文档盖掉源码编辑器
        self.sync_source_into_doc(cx);
        if let Some((_, doc)) = self.tab_doc_mut_by_id(pending.tab_id) {
            pending.block_id = relocate_uploaded_block(doc, pending.block_id, &pending.code);
        }
        let original = pending
            .original_image
            .as_ref()
            .map(|(block_id, old_url)| (*block_id, old_url.as_str()));
        let (is_active, finish, replaced_by) = match self.tab_doc_mut_by_id(pending.tab_id) {
            Some((is_active, doc)) => {
                let pos = doc.blocks.iter().position(|b| b.id() == pending.block_id);
                let finish =
                    doc.finish_whiteboard_upload(pending.block_id, &pending.code, original, &pending.alt, &url);
                // 上传完成后白板换成了图片：原图片所在块，或替换内联块的新段落
                let replaced_by = match finish {
                    WhiteboardUploadFinish::ImageUpdated => pending.original_image.as_ref().map(|(id, _)| *id),
                    WhiteboardUploadFinish::Replaced => pos.and_then(|p| doc.blocks.get(p)).map(RichBlock::id),
                    WhiteboardUploadFinish::Superseded => None,
                };
                (is_active, finish, replaced_by)
            }
            None => (false, WhiteboardUploadFinish::Superseded, None),
        };
        // 正等着从设置中心返回这块白板：换成新块 ID，返回时打开上传后的图片
        if let (Some(WhiteboardReturn::Doc { tab_id, blocks, .. }), Some(new_id)) =
            (self.whiteboard_return.as_mut(), replaced_by)
            && *tab_id == pending.tab_id
            && blocks.contains(&pending.block_id)
            && !blocks.contains(&new_id)
        {
            blocks.insert(0, new_id);
        }
        let locale = Self::locale(cx);
        if finish == WhiteboardUploadFinish::Superseded {
            window.push_notification(Notification::info(locale.text("wb_upload_superseded")), cx);
            return;
        }
        if is_active && self.mode != EditorViewMode::Wysiwyg {
            self.sync_source_editor_from_doc(false, window, cx);
        }
        window.push_notification(Notification::success(locale.text("wb_uploaded_notice")), cx);
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn save_local_excalidraw_svg(
        &mut self,
        target: WhiteboardTarget,
        path: PathBuf,
        uri: String,
        elements: Vec<Element>,
        extras: SceneExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let (res, inline): (Result<(), WbError>, _) = cx
                .background_spawn(async move {
                    let outline = wb_platform::is_hand_font_installed();
                    let res = svg_embed::export_excalidraw_svg_with_extras(
                        &elements, &extras, measure, true, outline,
                    )
                    .ok_or(WbError::EmptyCanvas)
                    .and_then(|svg| Ok(crate::storage::fileio::write_atomic(&path, svg.as_bytes())?));
                    // 写不进图片文件（只读、被占用、盘满）：画作改存到文档里，不能就这么丢了
                    let inline = (res.is_err() && !elements.is_empty())
                        .then(|| file::save_compact_with_extras(&elements, &extras, measure));
                    (res, inline)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let base_dir = this.asset_base_dir();
                match res {
                    Ok(()) => {
                        image_cache::reload_image(&uri, base_dir.as_deref());
                        this.drop_clean_tab_recovery(target.tab_id());
                        cx.notify();
                    }
                    Err(err) => {
                        let locale = Self::locale(cx);
                        let reason = err.display(locale);
                        let msg = match inline {
                            Some(json) => {
                                this.apply_whiteboard_result(target, WhiteboardWrite::InlineJson(json), window, cx);
                                locale.format("wb_file_save_fallback", "reason", &reason)
                            }
                            None => reason.to_string(),
                        };
                        window.push_notification(Notification::warning(msg), cx);
                    }
                }
            });
        })
        .detach();
    }

    /// 在后台线程光栅化白板并写入系统剪贴板（PNG + CF_DIB），避免阻塞 UI 渲染线程。
    pub(in crate::workspace) fn copy_whiteboard_block_image(
        &mut self,
        block_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(code) = self.doc.blocks.iter().find_map(|b| match b {
            RichBlock::CodeBlock { id, code, .. } if *id == block_id => Some(code.clone()),
            _ => None,
        }) else {
            return;
        };
        self.copy_whiteboard_source_image(code, window, cx);
    }

    /// 把一份白板场景 JSON 画成 2× PNG 放进剪贴板（后台出图，完成后提示）。
    pub(in crate::workspace) fn copy_whiteboard_source_image(
        &mut self,
        code: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dark = crate::ui::theme::is_dark(cx);
        cx.spawn_in(window, async move |_, cx| {
            let res: Result<(), WbError> = cx
                .background_spawn(async move {
                    let pm = whiteboard_engine::render_pixmap_for_copy(&code, dark)?;
                    wb_platform::copy_png(&pm)
                })
                .await;
            let _ = cx.update(|window, cx| {
                let locale = Self::locale(cx);
                match res {
                    Ok(()) => {
                        window.push_notification(
                            Notification::success(locale.text("wb_image_copied")),
                            cx,
                        );
                    }
                    Err(err) => {
                        window.push_notification(
                            Notification::warning(err.display(locale)),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }
}

/// 后台执行：导出官方 `.excalidraw.svg` 写入临时目录 → 调用 PicGo 上传 → 清理临时文件 → 返回 URL 与预热缓存图。
fn upload_elements_as_excalidraw_svg(
    picgo_path: &str,
    elements: &[Element],
    extras: &SceneExtras,
) -> Result<(String, Option<image_cache::CachedImage>), WbError> {
    let outline = wb_platform::is_hand_font_installed();
    let svg_str =
        svg_embed::export_excalidraw_svg_with_extras(elements, extras, measure, true, outline)
            .ok_or(WbError::EmptyCanvas)?;
    let tmp_dir = std::env::temp_dir().join("plume-whiteboard-upload");
    std::fs::create_dir_all(&tmp_dir)?;
    let tmp_file = tmp_dir.join(format!("wb-{}.excalidraw.svg", wb_platform::timestamp()));
    std::fs::write(&tmp_file, svg_str.as_bytes())?;
    let upload_res = picgo::upload_images(picgo_path, std::slice::from_ref(&tmp_file));
    let _ = std::fs::remove_file(&tmp_file);
    let urls = upload_res.map_err(WbError::PicGoFailed)?;
    let url = urls.into_iter().next().ok_or(WbError::PicGoNoUrl)?;
    let pre_cached = image_cache::rasterize_svg_bytes_for_display(svg_str.as_bytes(), 760.0, 2.0)
        .ok()
        .map(|(cached, _, _)| cached);
    Ok((url, pre_cached))
}

#[cfg(test)]
mod tests {
    use super::*;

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
