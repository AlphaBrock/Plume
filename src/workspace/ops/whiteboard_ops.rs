//! 工作区白板操作协调：
//! - 插入新建白板：按 PicGo 配置自动路由（已开启图床上传 → 模式 A `.excalidraw.svg` 上传，失败自动降级模式 B；未开启 → 模式 B 内联 JSON）；
//! - 编辑现有 ```` ```excalidraw ```` 内联块与 `.excalidraw.svg`（本地相对路径 / 远程图床 URL）图片；
//! - 关闭会话时即时释放 GPU 纹理、归还焦点，并在切标签/关窗前安全提交未落盘修改。

use std::path::PathBuf;

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::{AppContext as _, Context, Window};

use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::media::{image_cache, picgo, whiteboard_engine};
use crate::storage::ImageInsertAction;
use crate::whiteboard::codec::{file, svg_embed};
use crate::whiteboard::core::model::Element;
use crate::whiteboard::render::measure;
use crate::whiteboard::session::{SessionOutcome, WhiteboardSession};
use crate::whiteboard::{self, platform as wb_platform};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, SettingsPage};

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
    /// - WYSIWYG 模式下直接打开沉浸式白板编辑器，保存时按 PicGo 配置自动路由模式 A / 模式 B。
    pub(in crate::workspace) fn insert_whiteboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != EditorViewMode::Wysiwyg {
            let empty = whiteboard::empty_board_json();
            self.insert_source_snippet(&format!("\n```excalidraw\n{empty}\n```\n"), window, cx);
            return;
        }
        let insert_idx = self.current_block_index();
        self.close_transient_overlays();
        self.open_whiteboard_session_with(Vec::new(), window, cx, move |this, outcome, window, cx| {
            if let Some(elements) = outcome.saved_elements
                && !elements.is_empty()
            {
                if this.is_picgo_upload_enabled() {
                    this.commit_new_whiteboard_via_picgo(insert_idx, elements, window, cx);
                } else {
                    let json = file::save_compact(&elements, measure);
                    let next = this.doc.insert_whiteboard_block(insert_idx, json);
                    this.place_caret(LeafAddr::Block(next), Caret::new(0), false);
                }
            } else if !outcome.open_font_settings {
                // 用户新建未画任何图形直接关闭，仍插入空白白板占位方便后续随时双击进入
                let empty = whiteboard::empty_board_json();
                let next = this.doc.insert_whiteboard_block(insert_idx, empty);
                this.place_caret(LeafAddr::Block(next), Caret::new(0), false);
            }
        });
    }

    /// 打开指定内联 ```` ```excalidraw ```` 代码块的交互编辑器。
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
        let elements = file::load(code.trim()).map_or_else(Vec::new, |l| l.elements);
        self.close_transient_overlays();
        self.open_whiteboard_session_with(elements, window, cx, move |this, outcome, _, _| {
            if let Some(elements) = outcome.saved_elements {
                let compact = file::save_compact(&elements, measure);
                this.doc.update_code_block_by_id(block_id, compact);
            }
        });
    }

    /// 打开 `.excalidraw.svg` 图片（本地相对路径或 PicGo 远程 URL）进行二次无损编辑。
    pub(in crate::workspace) fn open_excalidraw_svg_image_editor(
        &mut self,
        img_addr: LeafAddr,
        img_piece_idx: usize,
        alt: String,
        uri: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let base_dir = self.asset_base_dir();
        let local_path = image_cache::resolve_local_image_path(&uri, base_dir.as_deref());
        let uri_clone = uri.clone();
        let locale = Self::locale(cx);
        cx.spawn_in(window, async move |this, cx| {
            let loaded: Result<Vec<Element>, String> = cx
                .background_spawn(async move {
                    let bytes = if let Some(path) = local_path.as_ref() {
                        std::fs::read(path).map_err(|e| e.to_string())?
                    } else if image_cache::is_remote_uri(&uri_clone) {
                        #[cfg(windows)]
                        {
                            let (status, _, body) = crate::platform::fetch_url_bytes(&uri_clone, "GET")
                                .map_err(|e| e.to_string())?;
                            if !(200..300).contains(&status) {
                                return Err(format!("HTTP {status}"));
                            }
                            body
                        }
                        #[cfg(not(windows))]
                        {
                            return Err("remote fetch unsupported".to_string());
                        }
                    } else {
                        return Err("找不到白板 SVG 文件".to_string());
                    };
                    let scene = svg_embed::extract_scene_json(&bytes)
                        .ok_or_else(|| "该 SVG 不包含可编辑的 Excalidraw 白板数据".to_string())?;
                    file::load(&scene)
                        .map(|l| l.elements)
                        .ok_or_else(|| "白板场景数据解析失败".to_string())
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match loaded {
                Ok(elements) => {
                    let base_dir = this.asset_base_dir();
                    let local_target = image_cache::resolve_local_image_path(&uri, base_dir.as_deref());
                    let uri_for_save = uri.clone();
                    let alt_for_save = alt.clone();
                    this.open_whiteboard_session_with(
                        elements,
                        window,
                        cx,
                        move |this, outcome, window, cx| {
                            let Some(elements) = outcome.saved_elements else {
                                return;
                            };
                            if let Some(path) = local_target {
                                this.save_local_excalidraw_svg(path, uri_for_save, elements, window, cx);
                            } else if this.is_picgo_upload_enabled() {
                                this.upload_and_update_image_svg(
                                    img_addr,
                                    img_piece_idx,
                                    alt_for_save,
                                    elements,
                                    window,
                                    cx,
                                );
                            } else {
                                // 无图床设备编辑远程图床白板：自动转为内联块保存，确保修改不丢失
                                let compact = file::save_compact(&elements, measure);
                                let next = this.doc.insert_whiteboard_block(img_addr.block_index(), compact);
                                this.place_caret(LeafAddr::Block(next), Caret::new(0), false);
                                window.push_notification(
                                    Notification::info(
                                        Self::locale(cx).text("settings_wb_storage_desc_inline"),
                                    ),
                                    cx,
                                );
                            }
                        },
                    );
                }
                Err(err) => {
                    window.push_notification(
                        Notification::warning(format!("{}: {err}", locale.text("wb_open_failed"))),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// 一键将现有内联 ```` ```excalidraw ```` 块导出 `.excalidraw.svg` 并通过 PicGo 上传转为跨设备可阅读图片链接。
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
            return;
        };
        if loaded.elements.is_empty() {
            return;
        }
        let locale = Self::locale(cx);
        let picgo_path = self.prefs.picgo_path.clone();
        let elements = loaded.elements;
        window.push_notification(Notification::info(locale.text("wb_uploading_picgo")), cx);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move { upload_elements_as_excalidraw_svg(&picgo_path, &elements) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                match outcome {
                    Ok((url, pre_cached)) => {
                        if let Some(cached) = pre_cached {
                            image_cache::seed_cached_image(&url, this.asset_base_dir().as_deref(), cached);
                        }
                        let alt = locale.text("wb_title");
                        this.doc.replace_block_with_image_paragraph(block_id, alt, &url);
                        window.push_notification(
                            Notification::success(locale.text("wb_uploaded_notice")),
                            cx,
                        );
                        cx.notify();
                    }
                    Err(reason) => {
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
        let insert_idx = self.current_block_index();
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
                    Some(file::save_compact(&loaded.elements, measure))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                if let Some(compact) = parsed {
                    let next = this.doc.insert_whiteboard_block(insert_idx, compact);
                    this.place_caret(LeafAddr::Block(next), Caret::new(0), false);
                    cx.notify();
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

    /// 切标签或关闭窗口前，安全提交并释放当前打开的白板编辑会话。
    pub(in crate::workspace) fn close_whiteboard_editor_if_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.whiteboard_editor.take() {
            let _ = session.update(cx, |s, _| {
                let _ = s.finish_and_take_elements();
            });
            wb_platform::set_whiteboard_active(false);
            image_cache::drain_dropped_images(window);
        }
    }

    fn open_whiteboard_session_with<F>(
        &mut self,
        initial_elements: Vec<Element>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_done: F,
    ) where
        F: FnOnce(&mut Self, SessionOutcome, &mut Window, &mut Context<Self>) + 'static,
    {
        let weak = cx.entity().downgrade();
        let default_dir = self.whiteboard_default_dir();
        let session = cx.new(|cx| {
            WhiteboardSession::new(
                initial_elements,
                default_dir,
                Box::new(move |outcome, window, cx| {
                    let open_settings = outcome.open_font_settings;
                    let _ = weak.update(cx, |this, cx| {
                        on_done(this, outcome, window, cx);
                        this.whiteboard_editor = None;
                        wb_platform::set_whiteboard_active(false);
                        image_cache::drain_dropped_images(window);
                        if open_settings {
                            this.show_home = true;
                            this.home.settings_open = true;
                            this.home.settings_page = SettingsPage::Editor;
                        } else {
                            window.focus(&this.focus_handle, cx);
                        }
                        cx.notify();
                    });
                }),
                window,
                cx,
            )
        });
        self.whiteboard_editor = Some(session);
        cx.notify();
    }

    fn commit_new_whiteboard_via_picgo(
        &mut self,
        insert_idx: usize,
        elements: Vec<Element>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        let picgo_path = self.prefs.picgo_path.clone();
        window.push_notification(Notification::info(locale.text("wb_uploading_picgo")), cx);
        cx.spawn_in(window, async move |this, cx| {
            let compact_fallback = file::save_compact(&elements, measure);
            let outcome = cx
                .background_spawn(async move { upload_elements_as_excalidraw_svg(&picgo_path, &elements) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                match outcome {
                    Ok((url, pre_cached)) => {
                        if let Some(cached) = pre_cached {
                            image_cache::seed_cached_image(&url, this.asset_base_dir().as_deref(), cached);
                        }
                        let alt = locale.text("wb_title");
                        let next = this.doc.insert_whiteboard_block(insert_idx, String::new());
                        if let Some(block_id) = this.doc.blocks.get(next).map(RichBlock::id) {
                            this.doc.replace_block_with_image_paragraph(block_id, alt, &url);
                        }
                        window.push_notification(
                            Notification::success(locale.text("wb_uploaded_notice")),
                            cx,
                        );
                        cx.notify();
                    }
                    Err(reason) => {
                        // 自动降级模式 B：写入内联代码块，绝不丢失用户画作
                        let next = this.doc.insert_whiteboard_block(insert_idx, compact_fallback);
                        this.place_caret(LeafAddr::Block(next), Caret::new(0), false);
                        let msg = locale.format("wb_upload_fallback", "reason", &reason);
                        window.push_notification(Notification::warning(msg), cx);
                        cx.notify();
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let res: Result<(), String> = cx
                .background_spawn(async move {
                    let outline = wb_platform::is_hand_font_installed();
                    let svg_str = svg_embed::export_excalidraw_svg(&elements, measure, true, outline)
                        .ok_or_else(|| "画布为空".to_string())?;
                    std::fs::write(&path, svg_str).map_err(|e| e.to_string())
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
                        window.push_notification(Notification::warning(err), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn upload_and_update_image_svg(
        &mut self,
        img_addr: LeafAddr,
        img_piece_idx: usize,
        alt: String,
        elements: Vec<Element>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        let picgo_path = self.prefs.picgo_path.clone();
        window.push_notification(Notification::info(locale.text("wb_uploading_picgo")), cx);
        cx.spawn_in(window, async move |this, cx| {
            let compact_fallback = file::save_compact(&elements, measure);
            let outcome = cx
                .background_spawn(async move { upload_elements_as_excalidraw_svg(&picgo_path, &elements) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let locale = Self::locale(cx);
                match outcome {
                    Ok((url, pre_cached)) => {
                        if let Some(cached) = pre_cached {
                            image_cache::seed_cached_image(&url, this.asset_base_dir().as_deref(), cached);
                        }
                        this.doc.push_undo();
                        if let Some(rt) = this.doc.leaf_rich_text_mut(img_addr) {
                            rt.update_image(img_piece_idx, alt.clone(), url);
                            this.doc.dirty = true;
                            this.doc.bump_revision();
                        }
                        window.push_notification(
                            Notification::success(locale.text("wb_uploaded_notice")),
                            cx,
                        );
                        cx.notify();
                    }
                    Err(reason) => {
                        let next = this.doc.insert_whiteboard_block(img_addr.block_index(), compact_fallback);
                        this.place_caret(LeafAddr::Block(next), Caret::new(0), false);
                        let msg = locale.format("wb_upload_fallback", "reason", &reason);
                        window.push_notification(Notification::warning(msg), cx);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// 导出白板预览为剪贴板 PNG+CF_DIB。
    pub(in crate::workspace) fn copy_whiteboard_block_image(
        &mut self,
        code: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dark = crate::ui::theme::is_dark(cx);
        let locale = Self::locale(cx);
        match whiteboard_engine::render_pixmap_for_copy(&code, dark)
            .and_then(|pm| wb_platform::copy_png(&pm))
        {
            Ok(()) => {
                window.push_notification(Notification::success(locale.text("wb_image_copied")), cx);
            }
            Err(err) => {
                window.push_notification(Notification::warning(err), cx);
            }
        }
    }
}

/// 后台执行：导出 `.excalidraw.svg` 写入临时目录 → 调用 PicGo 上传 → 清理临时文件 → 返回 URL 与预热缓存图。
fn upload_elements_as_excalidraw_svg(
    picgo_path: &str,
    elements: &[Element],
) -> Result<(String, Option<image_cache::CachedImage>), String> {
    let outline = wb_platform::is_hand_font_installed();
    let svg_str = svg_embed::export_excalidraw_svg(elements, measure, true, outline)
        .ok_or_else(|| "画布为空".to_string())?;
    let tmp_dir = std::env::temp_dir().join("plume-whiteboard-upload");
    std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    let tmp_file = tmp_dir.join(format!("wb-{}.excalidraw.svg", wb_platform::timestamp()));
    std::fs::write(&tmp_file, svg_str.as_bytes()).map_err(|e| e.to_string())?;
    let upload_res = picgo::upload_images(picgo_path, std::slice::from_ref(&tmp_file));
    let _ = std::fs::remove_file(&tmp_file);
    let urls = upload_res?;
    let url = urls
        .into_iter()
        .next()
        .ok_or_else(|| "PicGo 未返回图片 URL".to_string())?;
    let pre_cached = image_cache::rasterize_svg_bytes(svg_str.as_bytes(), 960.0, 2.0)
        .ok()
        .map(|(cached, _, _)| cached);
    Ok((url, pre_cached))
}
