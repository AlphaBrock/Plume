//! 本地图片/视频选择与缓存、外部文件拖放处理及行内 WebView2 视频播放器位置同步。

use std::fs;
use std::path::{Path, PathBuf};

use gpui_kit::{App, Bounds, Context, ExternalPaths, PathPromptOptions, Window, point, px};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;

use crate::markdown::richtext::{IMAGE_ATOM_LEN, LeafAddr, RichBlock, RichText};
use crate::media::{image_cache, video_player};
use crate::storage::{self, sidebar};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, UploadCleanup};

impl MarkdownWorkspace {
    // ---- 异步无卡死文件操作（GPUI 原生异步对话框 + 后台线程读写） ----

    pub(in crate::workspace) fn insert_image_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = Self::locale(cx).text("fmt_image");
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = dialog.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.insert_image_path(path, window, cx);
            });
        })
        .detach();
    }

    pub(in crate::workspace) fn cache_and_format_media_path(&self, kind: storage::MediaKind, source: &Path) -> (PathBuf, String) {
        // 一律复制到按年月日分类的图片/视频目录（~/Pictures/Plume/YYYY/MM/DD 或 ~/Videos/Plume/YYYY/MM/DD），写绝对路径：
        // 若源文件本就在 ~/Pictures/Plume/ 或 ~/Videos/Plume/（任意年月日目录）内则直接复用，不再重复复制
        if let Some(root) = storage::media_library_root(kind)
            && source.starts_with(&root) && source.is_file()
        {
            return (source.to_path_buf(), storage::markdown_abs_path(source));
        }
        let stored = storage::media_library_dated_dir(kind)
            .and_then(|dir| storage::copy_media_file_to(&dir, kind, source).ok())
            .unwrap_or_else(|| source.to_path_buf());
        let display = storage::markdown_abs_path(&stored);
        (stored, display)
    }

    /// 保存内存里的媒体（剪贴板截图等）到按年月日分类的图片/视频目录，返回实际文件和写进 Markdown 的绝对路径。
    pub(in crate::workspace) fn store_media_bytes(
        &self,
        kind: storage::MediaKind,
        bytes: &[u8],
        stem: &str,
        ext: &str,
    ) -> std::io::Result<(PathBuf, String)> {
        let dir = storage::media_library_dated_dir(kind)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no home dir"))?;
        let stored = storage::write_media_bytes_to(&dir, kind, bytes, stem, ext)?;
        let display = storage::markdown_abs_path(&stored);
        Ok((stored, display))
    }

    /// 格式化本地图片路径并按需解码预热缓存后插入文档。
    fn insert_local_image_formatted(
        &mut self,
        alt: String,
        stored_path: &Path,
        pre_decoded: Option<image_cache::CachedImage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let display_path = crate::media::picgo::format_local_image_markdown_path(
            stored_path,
            self.doc.file_path.as_deref(),
            self.prefs.image_prefer_relative,
            self.prefs.image_prepend_dot_slash,
            self.prefs.image_escape_url,
        );
        let base_dir = self.asset_base_dir();
        if let Some(cached) = pre_decoded {
            image_cache::seed_cached_image(&display_path, base_dir.as_deref(), cached);
        } else if fs::metadata(stored_path).is_ok_and(|m| m.len() <= 4 * 1024 * 1024)
            && let Ok(bytes) = fs::read(stored_path)
            && let Ok(cached) =
            image_cache::decode_image_bytes(&bytes, stored_path.to_str())
        {
            image_cache::seed_cached_image(&display_path, base_dir.as_deref(), cached);
        }
        self.insert_image_raw(alt, display_path, window, cx);
    }

    /// 异步调用 PicGo 上传已占位的本地图片文件：
    /// - 剪贴板图片已先临时缓存到 Plume 目录并插入占位语法，上传成功后替换链接；
    ///   临时文件只在确实替换成功后登记待删，等关掉那个标签或退出时、确认没有打开的文档再引用它才删
    ///   （撤销到上传之前仍能显示）。占位已找不到（标签关了、图被改了）就保留本地文件并如实提示。
    /// - 拖入/选中的本地文件已直接用原始绝对路径占位，上传成功后仅替换链接，绝不删除原文件。
    #[allow(clippy::too_many_arguments)]
    fn upload_and_replace_image(
        &mut self,
        tab_id: u64,
        source_path: PathBuf,
        placeholder_url: String,
        cached_png_bytes: Option<Vec<u8>>,
        delete_on_success: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let locale = Self::locale(cx);
        let picgo_path = self.prefs.picgo_path.clone();
        let escape_url = self.prefs.image_escape_url;
        let base_dir = self.asset_base_dir();
        window.push_notification(Notification::info(locale.text("picgo_uploading_notice")), cx);

        let upload_path = source_path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    let res = crate::media::picgo::upload_images(
                        &picgo_path,
                        std::slice::from_ref(&source_path),
                    );
                    match res {
                        Ok(urls) if !urls.is_empty() => {
                            // 删临时文件之前先解码一份供远程 URL 预热渲染缓存，切换链接时零闪烁
                            let pre_cached = if let Some(bytes) = cached_png_bytes {
                                image_cache::decode_image_bytes(&bytes, source_path.to_str()).ok()
                            } else if fs::metadata(&source_path)
                                .is_ok_and(|m| m.len() <= 4 * 1024 * 1024)
                            {
                                fs::read(&source_path).ok().and_then(|b| {
                                    image_cache::decode_image_bytes(&b, source_path.to_str()).ok()
                                })
                            } else {
                                None
                            };
                            Ok((urls[0].clone(), pre_cached))
                        }
                        Ok(_) => Err("empty URL".to_string()),
                        Err(err) => Err(err),
                    }
                })
                .await;

            let _ = this.update_in(cx, |this, window, cx| {
                let loc = Self::locale(cx);
                match outcome {
                    Ok((raw_url, pre_cached)) => {
                        let final_url = if escape_url {
                            crate::media::picgo::escape_markdown_image_url(&raw_url)
                        } else {
                            raw_url
                        };
                        if let Some(cached) = pre_cached {
                            image_cache::seed_cached_image(&final_url, base_dir.as_deref(), cached);
                        }
                        let replaced = this.replace_uploaded_image_placeholder(
                            tab_id,
                            &placeholder_url,
                            &final_url,
                            window,
                            cx,
                        );
                        if replaced {
                            if delete_on_success {
                                this.pending_upload_cleanup.borrow_mut().push(UploadCleanup {
                                    tab_id,
                                    path: upload_path.clone(),
                                    url: placeholder_url.clone(),
                                });
                            }
                            window.push_notification(
                                Notification::success(loc.text("picgo_upload_success_notice")),
                                cx,
                            );
                        } else {
                            let path = upload_path.display().to_string();
                            let msg = loc.format("picgo_upload_placeholder_missing_notice", "path", &path);
                            window.push_notification(Notification::warning(msg), cx);
                        }
                    }
                    Err(err) => {
                        let msg = loc.format("picgo_upload_failed_notice", "error", &err);
                        window.push_notification(Notification::error(msg), cx);
                    }
                }
            });
        })
        .detach();
    }

    /// 将指定标签文档里的占位图片路径无损替换为图床远程 URL（同时兼容 WYSIWYG、源码模式与后台标签），
    /// 返回是否真的替换到了（标签已关或占位已被改掉时为 false）。
    fn replace_uploaded_image_placeholder(
        &mut self,
        tab_id: u64,
        old_url: &str,
        new_url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let is_active = self
            .tabs
            .get(self.active_tab)
            .is_some_and(|t| t.id == tab_id);
        if is_active {
            if self.mode != EditorViewMode::Wysiwyg {
                let cur = self.source_editor.read(cx).text().to_string();
                let angle_needle = format!("(<{old_url}>)");
                let plain_needle = format!("({old_url})");
                let replacement = format!("({new_url})");
                let updated = if cur.contains(&angle_needle) {
                    Some(cur.replace(&angle_needle, &replacement))
                } else if cur.contains(&plain_needle) {
                    Some(cur.replace(&plain_needle, &replacement))
                } else {
                    None
                };
                let in_source = updated.is_some();
                if let Some(next_src) = updated {
                    self.with_sync_suppressed(|this| {
                        this.source_editor
                            .update(cx, |s, cx| s.set_value(next_src, window, cx));
                    });
                    self.doc.dirty = true;
                }
                let in_doc = self.doc.replace_image_url(old_url, new_url);
                cx.notify();
                return in_source || in_doc;
            } else {
                let replaced = self.doc.replace_image_url(old_url, new_url);
                if replaced {
                    if let Some((_, _, _, cur_url)) = self.selected_image_info()
                        && cur_url == new_url
                    {
                        let u = new_url.to_string();
                        self.with_sync_suppressed(|this| {
                            this.image_url_input
                                .update(cx, |s, cx| s.set_value(u, window, cx));
                        });
                    }
                    self.refresh_search(cx);
                }
                cx.notify();
                return replaced;
            }
        }
        let replaced = self
            .tabs
            .iter_mut()
            .find(|t| t.id == tab_id)
            .is_some_and(|tab| tab.doc.replace_image_url(old_url, new_url));
        if replaced {
            cx.notify();
        }
        replaced
    }

    /// 删除已上传图床、登记待删的本地临时图片：
    /// 平时只处理所属标签已经关掉的（标签还开着就可能被撤销回本地路径）；`quitting` 时处理全部。
    /// 任何打开的文档（含源码区当前内容、休眠标签的磁盘原文）还引用它就保留不删。
    pub(in crate::workspace) fn flush_upload_cleanup(&self, quitting: bool, cx: &App) {
        if self.pending_upload_cleanup.borrow().is_empty() {
            return;
        }
        let open_tab_ids: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let mut texts: Option<Vec<String>> = None;
        let mut collect_texts = || {
            let mut out = Vec::new();
            for ix in 0..self.tabs.len() {
                if ix == self.active_tab && self.mode != EditorViewMode::Wysiwyg {
                    out.push(self.source_editor.read(cx).text().to_string());
                } else if let Some(path) = self.tabs[ix].lazy_path() {
                    out.push(fs::read_to_string(path).unwrap_or_default());
                } else {
                    out.push(self.tab_doc(ix).to_markdown());
                }
            }
            out
        };
        self.pending_upload_cleanup.borrow_mut().retain(|item| {
            if !quitting && open_tab_ids.contains(&item.tab_id) {
                return true;
            }
            let texts = texts.get_or_insert_with(&mut collect_texts);
            if !texts.iter().any(|t| t.contains(item.url.as_str())) {
                let _ = fs::remove_file(&item.path);
            }
            false
        });
    }

    /// 剪贴板位图（截图等）按用户「图像」偏好写入本地目录或先临时缓存到 Plume 目录占位再通过 PicGo 上传替换。
    pub(in crate::workspace) fn insert_pasted_image_bytes(
        &mut self,
        png_bytes: Vec<u8>,
        cached: image_cache::CachedImage,
        stem: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = self.prefs.image_insert_action;
        if action == storage::ImageInsertAction::Upload {
            let stored: std::io::Result<(PathBuf, String)> = self
                .store_media_bytes(storage::MediaKind::Image, &png_bytes, &stem, "png")
                .or_else(|_| {
                    let fallback_dir = storage::data_dir()
                        .unwrap_or_else(std::env::temp_dir)
                        .join("upload_cache");
                    let path = storage::write_media_bytes_to(
                        &fallback_dir,
                        storage::MediaKind::Image,
                        &png_bytes,
                        &stem,
                        "png",
                    )?;
                    let display = storage::markdown_abs_path(&path);
                    Ok((path, display))
                });
            let (stored_path, placeholder_url) = match stored {
                Ok(v) => v,
                Err(error) => {
                    let msg = Self::locale(cx).format("error_notice", "error", &error);
                    window.push_notification(Notification::error(msg), cx);
                    return;
                }
            };
            let base_dir = self.asset_base_dir();
            image_cache::seed_cached_image(&placeholder_url, base_dir.as_deref(), cached);
            self.insert_image_raw("image".to_string(), placeholder_url.clone(), window, cx);
            let tab_id = self.tabs.get(self.active_tab).map(|t| t.id).unwrap_or(0);
            self.upload_and_replace_image(
                tab_id,
                stored_path,
                placeholder_url,
                Some(png_bytes),
                true,
                window,
                cx,
            );
            return;
        }

        let target_dir = crate::media::picgo::resolve_copy_target_dir(
            action,
            &self.prefs.image_custom_path,
            self.doc.file_path.as_deref(),
        );
        let saved = match target_dir {
            Some(dir) => storage::write_media_bytes_to(
                &dir,
                storage::MediaKind::Image,
                &png_bytes,
                &stem,
                "png",
            ),
            None => self
                .store_media_bytes(storage::MediaKind::Image, &png_bytes, &stem, "png")
                .map(|(p, _)| p),
        };
        match saved {
            Ok(stored_path) => {
                self.insert_local_image_formatted(
                    "image".to_string(),
                    &stored_path,
                    Some(cached),
                    window,
                    cx,
                );
                let locale = Self::locale(cx);
                window.push_notification(
                    Notification::success(locale.text("image_pasted_notice")),
                    cx,
                );
            }
            Err(error) => {
                let msg = Self::locale(cx).format("error_notice", "error", &error);
                window.push_notification(Notification::error(msg), cx);
            }
        }
    }

    pub(in crate::workspace) fn insert_image_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let alt = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("image")
            .to_string();
        let action = self.prefs.image_insert_action;
        if action == storage::ImageInsertAction::Upload {
            let placeholder_url = storage::markdown_abs_path(&path);
            let base_dir = self.asset_base_dir();
            if fs::metadata(&path).is_ok_and(|m| m.len() <= 4 * 1024 * 1024)
                && let Ok(bytes) = fs::read(&path)
                && let Ok(cached) = image_cache::decode_image_bytes(&bytes, path.to_str())
            {
                image_cache::seed_cached_image(&placeholder_url, base_dir.as_deref(), cached);
            }
            self.insert_image_raw(alt, placeholder_url.clone(), window, cx);
            let tab_id = self.tabs.get(self.active_tab).map(|t| t.id).unwrap_or(0);
            self.upload_and_replace_image(
                tab_id,
                path,
                placeholder_url,
                None,
                false,
                window,
                cx,
            );
            return;
        }
        let stored_path = match action {
            storage::ImageInsertAction::NoAction => path,
            _ => match crate::media::picgo::resolve_copy_target_dir(
                action,
                &self.prefs.image_custom_path,
                self.doc.file_path.as_deref(),
            ) {
                Some(target_dir) => {
                    if path.parent().is_some_and(|p| sidebar::same_path(p, &target_dir)) {
                        path
                    } else {
                        storage::copy_media_file_to(&target_dir, storage::MediaKind::Image, &path)
                            .unwrap_or(path)
                    }
                }
                None => self
                    .cache_and_format_media_path(storage::MediaKind::Image, &path)
                    .0,
            },
        };
        self.insert_local_image_formatted(alt, &stored_path, None, window, cx);
    }

    pub(in crate::workspace) fn insert_video_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = Self::locale(cx).text("fmt_video_local");
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = dialog.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.insert_video_path(path, window, cx);
            });
        })
        .detach();
    }

    pub(in crate::workspace) fn insert_video_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let (_, display_path) =
            self.cache_and_format_media_path(storage::MediaKind::Video, &path);
        self.insert_video_raw(display_path, window, cx);
    }

    pub(in crate::workspace) fn insert_video_raw(
        &mut self,
        src: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != EditorViewMode::Wysiwyg {
            let escaped = src.replace('&', "&amp;").replace('"', "&quot;");
            let snippet = format!("<video src=\"{escaped}\" controls></video>\n");
            self.source_editor.update(cx, |s, cx| {
                s.insert(snippet, window, cx);
                s.focus(window, cx);
            });
        } else {
            let idx = self.current_block_index();
            let v_idx = self.doc.insert_video_block(idx, &src);
            // 确保视频块后有一个可继续输入的空段落
            let next_idx = if v_idx + 1 < self.doc.blocks.len() {
                v_idx + 1
            } else {
                let pid = self.doc.alloc_id();
                self.doc.insert_block_after(
                    v_idx,
                    RichBlock::Paragraph {
                        id: pid,
                        content: RichText::default(),
                    },
                )
            };
            let addr = LeafAddr::Block(next_idx);
            self.focus_inserted_leaf(addr, window, cx);
        }
        cx.notify();
    }

    /// 拖拽本地文件夹、Markdown 文档或图片/视频进窗口（主页与编辑页通用）：
    /// - 拖入文件夹：直接切换并打开为工作区
    /// - 拖入一个或多个 Markdown / 文本文件：全部在新标签页中打开
    /// - 在编辑页拖入图片/视频：自动缓存并插入对应 Markdown / `<video>` 语法
    pub(in crate::workspace) fn on_external_paths_drop(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut dirs = Vec::new();
        let mut images = Vec::new();
        let mut videos = Vec::new();
        let mut whiteboards = Vec::new();
        let mut md_files = Vec::new();
        for p in paths.paths() {
            if p.is_dir() {
                dirs.push(p.clone());
                continue;
            }
            if !p.is_file() {
                continue;
            }
            if sidebar::is_markdown_file(p) {
                md_files.push(p.clone());
                continue;
            }
            let Some(ext) = p.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if ext.eq_ignore_ascii_case("excalidraw") {
                whiteboards.push(p.clone());
            } else if crate::markdown::richtext::is_image_extension(ext) {
                images.push(p.clone());
            } else if crate::markdown::richtext::is_video_extension(ext) {
                videos.push(p.clone());
            }
        }
        let locale = Self::locale(cx);
        if let Some(dir) = dirs.into_iter().next() {
            self.switch_workspace(dir, cx);
        }
        if !self.show_home && !whiteboards.is_empty() {
            for p in whiteboards {
                self.import_excalidraw_file_into_doc(p, window, cx);
            }
        }
        if !self.show_home && (!images.is_empty() || !videos.is_empty()) {
            let img_count = images.len();
            let vid_count = videos.len();
            for p in images {
                self.insert_image_path(p, window, cx);
            }
            for p in videos {
                self.insert_video_path(p, window, cx);
            }
            if vid_count > 0 && img_count == 0 {
                window.push_notification(
                    Notification::success(locale.text("video_inserted_notice")),
                    cx,
                );
            } else if self.prefs.image_insert_action != storage::ImageInsertAction::Upload {
                window.push_notification(
                    Notification::success(locale.text("image_pasted_notice")),
                    cx,
                );
            }
        }
        for md in md_files {
            self.open_file_from_path(md, window, cx);
        }
    }

    pub(in crate::workspace) fn play_inline_video(&mut self, block_id: u64, src: String, cx: &mut Context<Self>) {
        self.close_anchored_overlays();
        self.playing_video_id = Some(block_id);
        self.playing_video_src = Some(src);
        self.last_video_sync.set(None);
        cx.notify();
    }

    pub(in crate::workspace) fn stop_inline_video(&mut self) {
        if self.playing_video_id.is_some() || self.playing_video_src.is_some() {
            self.playing_video_id = None;
            self.playing_video_src = None;
            self.last_video_sync.set(None);
            video_player::close_inline_video();
        }
    }

    pub(in crate::workspace) fn has_blocking_overlay_state(&self) -> bool {
        self.show_home
            || self.image_viewer.is_some()
            || self.mode != EditorViewMode::Wysiwyg
            || self.overlay.command_palette.is_some()
            || self.overlay.slash_menu.is_some()
            || self.overlay.block_menu.is_some()
            || self.overlay.emoji_picker.is_some()
            || self.overlay.fence_menu.is_some()
            || self.editing_code_lang_id.is_some()
            || self.table_resize_block_id.is_some()
            || self.find.open
            || self.app_menu.is_some()
    }

    /// 重新加载指定图片：自动拦截在途重复请求，并在工具条展示加载中状态与完成后结果轻提示。
    pub(in crate::workspace) fn reload_image_with_feedback(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let base = self.asset_base_dir();
        let Some(rx) = image_cache::reload_image(&url, base.as_deref()) else {
            return;
        };
        cx.notify();
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(outcome) = rx.await else {
                return;
            };
            let _ = weak.update_in(cx, |_this, window, cx| {
                let loc = Self::locale(cx);
                match outcome {
                    Ok(()) => {
                        window.push_notification(
                            Notification::success(loc.text("image_reloaded_notice")),
                            cx,
                        );
                    }
                    Err(err) => {
                        let msg = loc.format("image_reload_failed_notice", "error", &err);
                        window.push_notification(Notification::error(msg), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 同步行内嵌入式 WebView2 视频播放器的屏幕位置与可见性（在下一帧排版完成后按实际边界精准对齐并裁剪到编辑区视口）。
    pub(in crate::workspace) fn sync_inline_video_overlay(&self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(vid_id), Some(vid_src)) = (self.playing_video_id, self.playing_video_src.clone())
        else {
            return;
        };
        if self.has_blocking_overlay_state() || window.has_active_dialog(cx) {
            if self.last_video_sync.get().is_none_or(|(_, _, vis)| vis) {
                self.last_video_sync.set(Some((vid_id, (0, 0, 0, 0), false)));
                video_player::hide_inline_video();
            }
            return;
        }
        let base_dir = self.asset_base_dir();
        let vbounds = self.video_viewport_bounds.clone();
        let sbounds = self.editor_scroll_bounds.clone();
        let last_sync = self.last_video_sync.clone();
        let weak = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let hide_once = || {
                if last_sync.get().is_none_or(|(_, _, vis)| vis) {
                    last_sync.set(Some((vid_id, (0, 0, 0, 0), false)));
                    video_player::hide_inline_video();
                }
            };
            let dialog_open = window.has_active_dialog(cx);
            let blocked = dialog_open
                || weak
                    .read_with(cx, |this, _| {
                        this.playing_video_id != Some(vid_id) || this.has_blocking_overlay_state()
                    })
                    .unwrap_or(true);
            if blocked {
                hide_once();
                return;
            }
            let Some(vr) = vbounds.borrow().get(&vid_id).copied() else {
                hide_once();
                return;
            };
            let clipped = if let Some(sr) = *sbounds.borrow() {
                let left = vr.left().max(sr.left());
                let top = vr.top().max(sr.top());
                let right = vr.right().min(sr.right());
                let bottom = vr.bottom().min(sr.bottom());
                if right - left < px(48.) || bottom - top < px(48.) {
                    hide_once();
                    return;
                }
                Bounds::from_corners(point(left, top), point(right, bottom))
            } else {
                vr
            };
            let scale = window.scale_factor();
            let rect = (
                (f32::from(clipped.origin.x) * scale).round() as i32,
                (f32::from(clipped.origin.y) * scale).round() as i32,
                (f32::from(clipped.size.width) * scale).round() as i32,
                (f32::from(clipped.size.height) * scale).round() as i32,
            );
            let next = Some((vid_id, rect, true));
            if last_sync.get() == next {
                return;
            }
            last_sync.set(next);
            video_player::open_or_sync_inline_video(
                vid_src.clone(),
                base_dir.clone(),
                rect,
                true,
                window,
                cx,
            );
        });
    }

    pub(in crate::workspace) fn insert_image_raw(
        &mut self,
        alt: String,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != EditorViewMode::Wysiwyg {
            let snippet = if url.contains([' ', '\t', '(', ')']) {
                format!("![{alt}](<{url}>)")
            } else {
                format!("![{alt}]({url})")
            };
            self.source_editor.update(cx, |s, cx| {
                s.insert(snippet, window, cx);
                s.focus(window, cx);
            });
        } else {
            let addr = self.cursor_leaf.unwrap_or(LeafAddr::Block(0));
            let offset = self.cursor_head.index;
            self.doc.push_undo();
            if let Some(rt) = self.doc.leaf_rich_text_mut(addr) {
                let next = rt.insert_image(offset, alt, url);
                self.doc.dirty = true;
                self.place_caret(addr, Caret::new(next), false);
            } else {
                let idx = self.current_block_index();
                let id = self.doc.alloc_id();
                let mut rt = RichText::default();
                rt.insert_image(0, alt, url);
                let inserted = self
                    .doc
                    .insert_block_after(idx, RichBlock::Paragraph { id, content: rt });
                self.place_caret(
                    LeafAddr::Block(inserted),
                    Caret::new(IMAGE_ATOM_LEN),
                    false,
                );
            }
            window.focus(&self.focus_handle, cx);
            self.schedule_caret_reveal(window, cx);
        }
        cx.notify();
    }

}
