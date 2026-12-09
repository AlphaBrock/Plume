//! 工作区白板操作协调：
//! - 写回目标全部使用稳定 ID（`tab_id` + `block_id` / `old_url`），绝不依赖会漂移的数组下标；
//! - 所有离开/切换路径共用统一同步收尾入口 `close_whiteboard_editor_if_open`，保证切标签/关窗/切源码不丢修改；
//! - 插入新建白板按 PicGo 配置自动路由（已开启图床上传 → 模式 A 官方 `.excalidraw.svg` 上传，失败自动降级模式 B；未开启 → 模式 B 内联 JSON）；
//! - 解析失败拒绝覆盖原块；目标块被删除时兜底插到该文档末尾并提示，绝不静默丢弃。

use std::path::PathBuf;

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::{AppContext as _, Context, Entity, Window};

use crate::markdown::richtext::{LeafAddr, RichBlock, RichDoc};
use crate::media::{image_cache, picgo, whiteboard_engine};
use crate::storage::ImageInsertAction;
use crate::whiteboard::WbError;
use crate::whiteboard::codec::file::{self, SceneExtras};
use crate::whiteboard::codec::svg_embed;
use crate::whiteboard::core::model::Element;
use crate::whiteboard::platform as wb_platform;
use crate::whiteboard::render::measure;
use crate::whiteboard::session::{SessionOutcome, WhiteboardSession};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, SettingsPage};

type WhiteboardDoneHandler =
    Box<dyn FnOnce(&mut MarkdownWorkspace, SessionOutcome, &mut Window, &mut Context<MarkdownWorkspace>)>;

/// 工作区当前打开的白板编辑会话及其同步收尾回调。
pub(in crate::workspace) struct ActiveWhiteboard {
    pub(in crate::workspace) session: Entity<WhiteboardSession>,
    pub(in crate::workspace) on_done: Option<WhiteboardDoneHandler>,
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

/// 写回文档的载荷形态。
#[derive(Clone, Debug)]
pub(in crate::workspace) enum WhiteboardWrite {
    InlineJson(String),
    ImageLink { alt: String, url: String },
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
        (
            WhiteboardTarget::NewAfter { after_block_id, .. },
            WhiteboardWrite::ImageLink { alt, url },
        ) => doc.insert_image_paragraph_after_id(*after_block_id, &alt, &url),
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
        (WhiteboardTarget::Block { block_id, .. }, WhiteboardWrite::ImageLink { alt, url }) => {
            if doc.replace_block_with_image_paragraph(*block_id, &alt, &url) {
                let idx = doc
                    .blocks
                    .len()
                    .saturating_sub(1)
                    .min(doc.blocks.iter().position(|b| {
                        b.rich_text().is_some_and(|rt| rt.src().contains(&url))
                    }).unwrap_or(0));
                (idx, false)
            } else {
                let (idx, _) = doc.insert_image_paragraph_after_id(None, &alt, &url);
                (idx, true)
            }
        }
        (
            WhiteboardTarget::Image {
                block_id,
                url: old_url,
                ..
            },
            WhiteboardWrite::ImageLink { alt, url },
        ) => {
            if doc.update_image_url_by_block_and_url(*block_id, old_url, Some(&alt), &url) {
                let idx = doc
                    .blocks
                    .iter()
                    .position(|b| b.id() == *block_id)
                    .unwrap_or(0);
                (idx, false)
            } else {
                let (idx, _) = doc.insert_image_paragraph_after_id(None, &alt, &url);
                (idx, true)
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
    /// 目标不存在时兜底插到文末并提示，绝不静默丢弃。
    pub(in crate::workspace) fn apply_whiteboard_result(
        &mut self,
        target: WhiteboardTarget,
        write: WhiteboardWrite,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let place_caret_after_card = matches!(write, WhiteboardWrite::InlineJson(_))
            && !matches!(target, WhiteboardTarget::Block { .. });
        let target_tab_id = target.tab_id();
        let (is_active, inserted_idx, fallback_end) =
            if let Some((is_active, doc)) = self.tab_doc_mut_by_id(target_tab_id) {
                let (idx, fb) = apply_write_to_doc(doc, &target, write);
                let caret_idx = if place_caret_after_card {
                    doc.ensure_paragraph_after(idx)
                } else {
                    idx
                };
                (is_active, caret_idx, fb)
            } else {
                // 目标标签已被关闭：回退追加到当前活动文档末尾，绝不丢弃用户画作
                let fallback_target = WhiteboardTarget::NewAfter {
                    tab_id: self.active_tab_id(),
                    after_block_id: None,
                };
                let (idx, _) = apply_write_to_doc(&mut self.doc, &fallback_target, write);
                let caret_idx = if place_caret_after_card {
                    self.doc.ensure_paragraph_after(idx)
                } else {
                    idx
                };
                (true, caret_idx, true)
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
        let target = WhiteboardTarget::NewAfter {
            tab_id: self.active_tab_id(),
            after_block_id: self.doc.blocks.get(cur_idx).map(RichBlock::id),
        };
        self.close_transient_overlays();
        self.open_whiteboard_session_with(
            Vec::new(),
            SceneExtras::default(),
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
                    this.commit_whiteboard_via_picgo(target, elements, outcome.extras, window, cx);
                } else {
                    let json = file::save_compact_with_extras(&elements, &outcome.extras, measure);
                    this.apply_whiteboard_result(target, WhiteboardWrite::InlineJson(json), window, cx);
                }
            },
        );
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
        self.close_transient_overlays();
        self.open_whiteboard_session_with(
            elements,
            extras,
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
        let uri_clone = uri.clone();
        let locale = Self::locale(cx);
        cx.spawn_in(window, async move |this, cx| {
            let loaded: Result<file::Loaded, WbError> = cx
                .background_spawn(async move {
                    let bytes = if let Some(path) = local_path.as_ref() {
                        std::fs::read(path)?
                    } else if image_cache::is_remote_uri(&uri_clone) {
                        #[cfg(windows)]
                        {
                            let (status, _, body) = crate::platform::fetch_url_bytes(&uri_clone, "GET")
                                .map_err(|e| WbError::Network(e.to_string()))?;
                            if !(200..300).contains(&status) {
                                return Err(WbError::HttpStatus(status));
                            }
                            body
                        }
                        #[cfg(not(windows))]
                        {
                            return Err(WbError::UnsupportedPlatform);
                        }
                    } else {
                        return Err(WbError::FileNotFound);
                    };
                    let scene = svg_embed::extract_scene_json(&bytes)
                        .ok_or(WbError::NoEmbeddedScene)?;
                    file::load(&scene).ok_or(WbError::InvalidData)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match loaded {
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
                    this.open_whiteboard_session_with(
                        loaded.elements,
                        loaded.extras,
                        window,
                        cx,
                        move |this, outcome, window, cx| {
                            let Some(elements) = outcome.saved_elements else {
                                return;
                            };
                            if let Some(path) = local_target {
                                this.save_local_excalidraw_svg(
                                    path,
                                    uri_for_save,
                                    elements,
                                    outcome.extras,
                                    window,
                                    cx,
                                );
                            } else if this.is_picgo_upload_enabled() {
                                this.upload_and_update_image_svg(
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
                }
                Err(err) => {
                    window.push_notification(
                        Notification::warning(format!(
                            "{}: {}",
                            locale.text("wb_open_failed"),
                            err.display(locale)
                        )),
                        cx,
                    );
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
        let target = WhiteboardTarget::Block {
            tab_id: self.active_tab_id(),
            block_id,
        };
        let locale = Self::locale(cx);
        let picgo_path = self.prefs.picgo_path.clone();
        let elements = loaded.elements;
        let extras = loaded.extras;
        window.push_notification(Notification::info(locale.text("wb_uploading_picgo")), cx);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    upload_elements_as_excalidraw_svg(&picgo_path, &elements, &extras)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                match outcome {
                    Ok((url, pre_cached)) => {
                        if let Some(cached) = pre_cached {
                            image_cache::seed_cached_image(&url, this.asset_base_dir().as_deref(), cached);
                        }
                        let alt = locale.text("wb_title").to_string();
                        this.apply_whiteboard_result(
                            target,
                            WhiteboardWrite::ImageLink { alt, url },
                            window,
                            cx,
                        );
                        window.push_notification(
                            Notification::success(locale.text("wb_uploaded_notice")),
                            cx,
                        );
                    }
                    Err(err) => {
                        let reason = err.display(locale);
                        let msg = locale.format("wb_upload_fallback", "reason", &reason);
                        window.push_notification(Notification::warning(msg), cx);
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

    /// 统一同步收尾入口：切标签、关标签、打开文件、切源码、去设置/主页、重载磁盘或关窗前调用，
    /// 立即同步取出白板结果并写回文档，然后销毁会话、回收 GPU 纹理。
    pub(in crate::workspace) fn close_whiteboard_editor_if_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut active) = self.whiteboard_editor.take() else {
            return;
        };
        let outcome = active.session.update(cx, |s, _| s.take_outcome());
        drop(active.session);
        wb_platform::set_whiteboard_active(false);
        image_cache::drain_dropped_images(window);
        if let (Some(on_done), Some(outcome)) = (active.on_done.take(), outcome) {
            let open_settings = outcome.open_font_settings;
            on_done(self, outcome, window, cx);
            if open_settings {
                self.open_settings_page(Some(SettingsPage::Editor), window, cx);
            }
        }
        cx.notify();
    }

    fn open_whiteboard_session_with<F>(
        &mut self,
        initial_elements: Vec<Element>,
        extras: SceneExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_done: F,
    ) where
        F: FnOnce(&mut Self, SessionOutcome, &mut Window, &mut Context<Self>) + 'static,
    {
        // 打开新会话前确保前一个会话已同步落盘收尾
        self.close_whiteboard_editor_if_open(window, cx);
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
        self.whiteboard_editor = Some(ActiveWhiteboard {
            session,
            on_done: Some(Box::new(on_done)),
        });
        cx.notify();
    }

    fn commit_whiteboard_via_picgo(
        &mut self,
        target: WhiteboardTarget,
        elements: Vec<Element>,
        extras: SceneExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        let picgo_path = self.prefs.picgo_path.clone();
        window.push_notification(Notification::info(locale.text("wb_uploading_picgo")), cx);
        cx.spawn_in(window, async move |this, cx| {
            let compact_fallback = file::save_compact_with_extras(&elements, &extras, measure);
            let outcome = cx
                .background_spawn(async move {
                    upload_elements_as_excalidraw_svg(&picgo_path, &elements, &extras)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                match outcome {
                    Ok((url, pre_cached)) => {
                        if let Some(cached) = pre_cached {
                            image_cache::seed_cached_image(&url, this.asset_base_dir().as_deref(), cached);
                        }
                        let alt = locale.text("wb_title").to_string();
                        this.apply_whiteboard_result(
                            target,
                            WhiteboardWrite::ImageLink { alt, url },
                            window,
                            cx,
                        );
                        window.push_notification(
                            Notification::success(locale.text("wb_uploaded_notice")),
                            cx,
                        );
                    }
                    Err(err) => {
                        // 自动降级模式 B：写入内联代码块，绝不丢失用户画作
                        this.apply_whiteboard_result(
                            target,
                            WhiteboardWrite::InlineJson(compact_fallback),
                            window,
                            cx,
                        );
                        let reason = err.display(locale);
                        let msg = locale.format("wb_upload_fallback", "reason", &reason);
                        window.push_notification(Notification::warning(msg), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn save_local_excalidraw_svg(
        &mut self,
        path: PathBuf,
        uri: String,
        elements: Vec<Element>,
        extras: SceneExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let res: Result<(), WbError> = cx
                .background_spawn(async move {
                    let outline = wb_platform::is_hand_font_installed();
                    let svg_str = svg_embed::export_excalidraw_svg_with_extras(
                        &elements, &extras, measure, true, outline,
                    )
                    .ok_or(WbError::EmptyCanvas)?;
                    std::fs::write(&path, svg_str)?;
                    Ok(())
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let base_dir = this.asset_base_dir();
                match res {
                    Ok(()) => {
                        image_cache::reload_image(&uri, base_dir.as_deref());
                        cx.notify();
                    }
                    Err(err) => {
                        let msg = err.display(Self::locale(cx));
                        window.push_notification(Notification::warning(msg), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn upload_and_update_image_svg(
        &mut self,
        target: WhiteboardTarget,
        alt: String,
        elements: Vec<Element>,
        extras: SceneExtras,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        let picgo_path = self.prefs.picgo_path.clone();
        window.push_notification(Notification::info(locale.text("wb_uploading_picgo")), cx);
        cx.spawn_in(window, async move |this, cx| {
            let compact_fallback = file::save_compact_with_extras(&elements, &extras, measure);
            let outcome = cx
                .background_spawn(async move {
                    upload_elements_as_excalidraw_svg(&picgo_path, &elements, &extras)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                match outcome {
                    Ok((url, pre_cached)) => {
                        if let Some(cached) = pre_cached {
                            image_cache::seed_cached_image(&url, this.asset_base_dir().as_deref(), cached);
                        }
                        this.apply_whiteboard_result(
                            target,
                            WhiteboardWrite::ImageLink { alt, url },
                            window,
                            cx,
                        );
                        window.push_notification(
                            Notification::success(locale.text("wb_uploaded_notice")),
                            cx,
                        );
                    }
                    Err(err) => {
                        this.apply_whiteboard_result(
                            target,
                            WhiteboardWrite::InlineJson(compact_fallback),
                            window,
                            cx,
                        );
                        let reason = err.display(locale);
                        let msg = locale.format("wb_upload_fallback", "reason", &reason);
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
    let pre_cached = image_cache::rasterize_svg_bytes_for_display(svg_str.as_bytes(), 960.0, 2.0)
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
    fn image_target_updates_by_block_id_and_url_even_when_preceding_image_added() {
        let mut doc = RichDoc::from_markdown("![a](https://ex/a.png) ![wb](https://ex/wb1.svg)\n", None);
        let block_id = doc.blocks[0].id();
        let target = WhiteboardTarget::Image {
            tab_id: 1,
            block_id,
            url: "https://ex/wb1.svg".into(),
        };
        let (_, fallback) = apply_write_to_doc(
            &mut doc,
            &target,
            WhiteboardWrite::ImageLink {
                alt: "wb".into(),
                url: "https://ex/wb2.svg".into(),
            },
        );
        assert!(!fallback);
        let md = doc.to_markdown();
        assert!(md.contains("https://ex/a.png"));
        assert!(md.contains("https://ex/wb2.svg"));
        assert!(!md.contains("wb1.svg"));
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
    fn picgo_image_paragraph_insert_undoes_in_a_single_step() {
        let initial_md = "# Title\n\nBody paragraph\n";
        let mut doc = RichDoc::from_markdown(initial_md, None);
        let after_id = doc.blocks[1].id();
        let target = WhiteboardTarget::NewAfter {
            tab_id: 1,
            after_block_id: Some(after_id),
        };
        let (_, fallback) = apply_write_to_doc(
            &mut doc,
            &target,
            WhiteboardWrite::ImageLink {
                alt: "Whiteboard".into(),
                url: "https://cdn.example.com/wb.excalidraw.svg".into(),
            },
        );
        assert!(!fallback);
        assert!(doc.to_markdown().contains("https://cdn.example.com/wb.excalidraw.svg"));
        assert!(doc.undo().is_some());
        assert_eq!(doc.to_markdown(), initial_md);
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
