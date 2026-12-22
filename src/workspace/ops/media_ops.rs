//! 本地图片/视频选择与缓存、外部文件拖放处理及行内 WebView2 视频播放器位置同步。

use std::fs;
use std::path::{Path, PathBuf};

use gpui_kit::{App, Bounds, Context, ExternalPaths, PathPromptOptions, Window, point, px};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;

use crate::markdown::richtext::{IMAGE_ATOM_LEN, LeafAddr, RichBlock, RichText, video_html};
use crate::media::{image_cache, video_player};
use crate::storage::{self, sidebar};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::{EditorViewMode, UploadCleanup};

/// 不超过这么大的视频当场复制，感觉不到卡
const VIDEO_COPY_INLINE_BYTES: u64 = 8 * 1024 * 1024;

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

    /// 粘贴 HTML 时处理其中一张图片的地址，返回写进 Markdown 的地址：
    /// - data URI 和本地图片（Word 复制时放在临时目录的 `clip_image001.png` 等）存进图片目录，
    ///   目录按「图像」偏好的复制位置，没设就是媒体库的按日期目录；文件名带内容哈希，同一张图只存一份；
    /// - 远程图片保留原链接；
    /// - 其他（`cid:`、`blob:`、读不到的本地文件）返回 `None`，丢掉这张图。
    ///
    /// 选了「上传到图床」时也只存到本地，不逐张调用 PicGo。
    pub(in crate::workspace) fn store_pasted_html_image(&self, src: &str) -> Option<String> {
        const MAX_PASTED_IMAGE_BYTES: usize = 32 * 1024 * 1024;
        let src = src.trim();
        let lower = src.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Some(src.to_string());
        }
        let target_dir = crate::media::picgo::resolve_copy_target_dir(
            self.prefs.image_insert_action,
            &self.prefs.image_custom_path,
            self.doc.file_path.as_deref(),
        )
        .or_else(|| storage::media_library_dated_dir(storage::MediaKind::Image))?;
        let stored = if let Some(rest) = src.strip_prefix("data:") {
            let (meta, payload) = rest.split_once(',')?;
            let meta = meta.to_ascii_lowercase();
            if !meta.starts_with("image/") || !meta.contains(";base64") {
                return None;
            }
            let ext = match meta.split(';').next().unwrap_or("") {
                "image/jpeg" | "image/jpg" => "jpg",
                "image/gif" => "gif",
                "image/webp" => "webp",
                "image/bmp" => "bmp",
                "image/svg+xml" => "svg",
                _ => "png",
            };
            if payload.len() / 4 * 3 > MAX_PASTED_IMAGE_BYTES {
                return None;
            }
            let bytes = crate::export::docx::media::base64_decode(payload)?;
            if bytes.is_empty() {
                return None;
            }
            let stem = format!("paste-{}", crate::platform::timestamp_slug());
            storage::write_media_bytes_to(&target_dir, storage::MediaKind::Image, &bytes, &stem, ext)
                .ok()?
        } else {
            let path = image_cache::resolve_local_image_path(src, None)?;
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !crate::markdown::richtext::is_image_extension(ext) {
                return None;
            }
            match storage::media_library_root(storage::MediaKind::Image) {
                Some(root) if path.starts_with(&root) => path,
                _ => storage::copy_media_file_to(&target_dir, storage::MediaKind::Image, &path).ok()?,
            }
        };
        Some(crate::media::picgo::format_local_image_markdown_path(
            &stored,
            self.doc.file_path.as_deref(),
            self.prefs.image_prefer_relative,
            self.prefs.image_prepend_dot_slash,
            self.prefs.image_escape_url,
        ))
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
            if self.source_editor_live() {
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
                if ix == self.active_tab && self.source_editor_live() {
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
        let in_library = storage::media_library_root(storage::MediaKind::Video).is_some_and(|root| path.starts_with(root));
        let small = fs::metadata(&path).is_ok_and(|meta| meta.len() <= VIDEO_COPY_INLINE_BYTES);
        if in_library || small {
            let (_, display_path) = self.cache_and_format_media_path(storage::MediaKind::Video, &path);
            self.insert_video_raw(display_path, window, cx);
            return;
        }
        // 大文件要复制好几秒：先指向原文件插进去，后台复制好了再换成媒体库里的那份。
        // 中途退出、撤销、标签关掉或者复制失败，文档里都还是能放的原文件
        let original = storage::markdown_abs_path(&path);
        self.insert_video_raw(original.clone(), window, cx);
        let Some(dir) = storage::media_library_dated_dir(storage::MediaKind::Video) else {
            return;
        };
        let tab_id = self.tabs.get(self.active_tab).map_or(0, |tab| tab.id);
        cx.spawn_in(window, async move |this, cx| {
            let copied = cx
                .background_spawn(async move { storage::copy_media_file_to(&dir, storage::MediaKind::Video, &path) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match copied {
                Ok(stored) => this.replace_video_src(tab_id, &original, &storage::markdown_abs_path(&stored), window, cx),
                Err(error) => {
                    let msg = Self::locale(cx).format("video_copy_failed_notice", "error", &error);
                    window.push_notification(Notification::warning(msg), cx);
                }
            });
        })
        .detach();
    }

    /// 视频复制好了，把那个标签里指向原文件的换过来。标签关了或者正休眠就不换，原文件的地址一样能放。
    fn replace_video_src(&mut self, tab_id: u64, old: &str, new: &str, window: &mut Window, cx: &mut Context<Self>) {
        let is_active = self.tabs.get(self.active_tab).is_some_and(|tab| tab.id == tab_id);
        if !is_active {
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
                tab.doc.replace_video_src(old, new);
            }
        } else if self.source_editor_live() {
            let (old, new) = (video_html(old), video_html(new));
            // 从后往前逐处换，光标和滚动位置不动
            let text = self.source_editor.read(cx).text().to_string();
            let found: Vec<usize> = text.match_indices(&old).map(|(at, _)| at).collect();
            self.source_editor.update(cx, |editor, cx| {
                for start in found.into_iter().rev() {
                    let (end, new_end) = (start + old.len(), start + new.len());
                    let user = editor.selections();
                    editor.set_selected_range(start..end, cx);
                    editor.replace(new.clone(), window, cx);
                    let shift = |at: usize| if at >= end { at - end + new_end } else { at.min(new_end) };
                    editor.set_selections(user.into_iter().map(|(range, reversed)| (shift(range.start)..shift(range.end), reversed)).collect(), cx);
                }
            });
        } else if self.doc.replace_video_src(old, new) {
            self.refresh_search(cx);
        }
        cx.notify();
    }

    pub(in crate::workspace) fn insert_video_raw(
        &mut self,
        src: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != EditorViewMode::Wysiwyg {
            self.ensure_source_loaded(window, cx);
            let snippet = format!("{}\n", video_html(&src));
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
            self.trigger_flow_expand(v_idx, Some(56.0), cx);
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
        if self.block_drag_span().is_none() {
            self.block_drag = None;
        }
        self.playing_video_id = Some(block_id);
        self.playing_video_src = Some(src.clone());
        self.playing_video_started = Some(std::time::Instant::now());
        self.last_video_sync.set(None);
        // 65ms 宽限期后再渐显加载提示胶囊：热复用秒开时不闪任何加载文字，冷启动时柔和过渡
        let base_dir = self.asset_base_dir();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(70))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.playing_video_id == Some(block_id)
                    && !video_player::is_inline_video_ready(&src, base_dir.as_deref())
                {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// 文档内停止当前播放：清空媒体并隐藏，但保留已预热的 WebView2 实例以便下次秒开。
    pub(in crate::workspace) fn stop_inline_video(&mut self) {
        if self.playing_video_id.is_some() || self.playing_video_src.is_some() {
            self.playing_video_id = None;
            self.playing_video_src = None;
            self.playing_video_started = None;
            self.last_video_sync.set(None);
            video_player::pause_and_hide_inline_video();
        }
    }

    /// 离开编辑视图（返回主页、切标签、切源码、进放映）时彻底销毁 WebView2 实例释放内存。
    pub(in crate::workspace) fn close_inline_video_runtime(&mut self) {
        self.playing_video_id = None;
        self.playing_video_src = None;
        self.playing_video_started = None;
        self.last_video_sync.set(None);
        video_player::close_inline_video();
    }

    pub(in crate::workspace) fn has_blocking_overlay_state(&self) -> bool {
        self.show_home
            || self.document_covered()
            || self.block_drag_span().is_some()
            || self.table_dragging()
            || self.mode != EditorViewMode::Wysiwyg
            || self.overlay.slash_menu.is_some()
            || self.overlay.block_menu.is_some()
            || self.overlay.emoji_picker.is_some()
            || self.overlay.fence_menu.is_some()
            || self.editing_code_lang_id.is_some()
            || self.table_resize_block_id.is_some()
            || self.find.open
            || self.app_menu.is_some()
            || self.exiting_app_menu.is_some()
            || self.more_menu_open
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
        let dark = crate::ui::theme::is_dark(cx);
        let reduce_motion = cx.reduce_motion();
        let base_dir = self.asset_base_dir();
        let audio_only = video_player::is_audio_only(
            &vid_src,
            video_player::peek_video_meta(&vid_src, base_dir.as_deref()).as_deref(),
        );
        if self.has_blocking_overlay_state() || window.has_active_dialog(cx) {
            if self.last_video_sync.get().is_none_or(|s| s.visible) {
                self.last_video_sync.set(Some(crate::workspace::VideoSyncState {
                    block_id: vid_id,
                    rect: (0, 0, 0, 0),
                    visible: false,
                    dark,
                    audio_only,
                    clip_edges: 0,
                    reduce_motion,
                }));
                video_player::hide_inline_video();
            }
            return;
        }
        let vbounds = self.video_viewport_bounds.clone();
        let sbounds = self.editor_scroll_bounds.clone();
        let last_sync = self.last_video_sync.clone();
        let weak = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let hide_once = || {
                if last_sync.get().is_none_or(|s| s.visible) {
                    last_sync.set(Some(crate::workspace::VideoSyncState {
                        block_id: vid_id,
                        rect: (0, 0, 0, 0),
                        visible: false,
                        dark,
                        audio_only,
                        clip_edges: 0,
                        reduce_motion,
                    }));
                    video_player::hide_inline_video();
                }
            };
            let blocked = window.has_active_dialog(cx)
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
            let scale = window.scale_factor();
            let Some((rect, clip_edges)) =
                compute_inline_video_overlay_rect(vr, *sbounds.borrow(), scale)
            else {
                hide_once();
                return;
            };
            let next = Some(crate::workspace::VideoSyncState {
                block_id: vid_id,
                rect,
                visible: true,
                dark,
                audio_only,
                clip_edges,
                reduce_motion,
            });
            if last_sync.get() == next {
                return;
            }
            last_sync.set(next);
            video_player::open_or_sync_inline_video(
                vid_src.clone(),
                base_dir.clone(),
                video_player::InlineVideoLayout {
                    rect,
                    visible: true,
                    dark,
                    audio_only,
                    clip_edges,
                    reduce_motion,
                },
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
            self.ensure_source_loaded(window, cx);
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

/// 按视频视口框与非滚动编辑区视口计算嵌入式 WebView2 子窗口的物理像素矩形与被裁切边缘位掩码；
/// 不再做 1px 内缩或 1-bit GDI 圆角裁剪，而是完整覆盖视口矩形并在 WebView2 内部用 GPU 抗锯齿 CSS
/// 绘制 8px 圆角边框与匹配卡片底色的外角，彻底消除锯齿黑边与尖角；不可见或可见区域过小时返回 `None`。
pub(in crate::workspace) fn compute_inline_video_overlay_rect(
    vr: Bounds<gpui_kit::Pixels>,
    sr: Option<Bounds<gpui_kit::Pixels>>,
    scale: f32,
) -> Option<((i32, i32, i32, i32), u8)> {
    if vr.size.width < px(48.) || vr.size.height < px(44.) {
        return None;
    }
    let (clipped, clip_edges) = if let Some(sr) = sr {
        let left = vr.left().max(sr.left());
        let top = vr.top().max(sr.top());
        let right = vr.right().min(sr.right());
        let bottom = vr.bottom().min(sr.bottom());
        if right - left < px(48.) || bottom - top < px(44.) {
            return None;
        }
        let mut edges = 0u8;
        if top > vr.top() {
            edges |= video_player::CLIP_TOP;
        }
        if right < vr.right() {
            edges |= video_player::CLIP_RIGHT;
        }
        if bottom < vr.bottom() {
            edges |= video_player::CLIP_BOTTOM;
        }
        if left > vr.left() {
            edges |= video_player::CLIP_LEFT;
        }
        (Bounds::from_corners(point(left, top), point(right, bottom)), edges)
    } else {
        (vr, 0)
    };
    // 外扩取整（floor/ceil）确保高分屏亚像素下不漏出底层的深色占位细缝；外围 10px 均是与 WebView2 外角同色的卡片底色
    let x0 = (f32::from(clipped.left()) * scale).floor() as i32;
    let y0 = (f32::from(clipped.top()) * scale).floor() as i32;
    let x1 = (f32::from(clipped.right()) * scale).ceil() as i32;
    let y1 = (f32::from(clipped.bottom()) * scale).ceil() as i32;
    let rect = (x0, y0, (x1 - x0).max(0), (y1 - y0).max(0));
    Some((rect, clip_edges))
}

#[cfg(test)]
mod video_overlay_rect_tests {
    use super::compute_inline_video_overlay_rect;
    use crate::media::video_player::{CLIP_BOTTOM, CLIP_TOP};
    use gpui_kit::{Bounds, point, px, size};

    #[test]
    fn unclipped_audio_card_in_viewport_keeps_all_four_rounded_corners() {
        let sr = Bounds::new(point(px(300.), px(72.)), size(px(1028.), px(750.)));
        let vr = Bounds::new(point(px(372.), px(334.)), size(px(890.), px(68.)));
        let (rect, clip_edges) = compute_inline_video_overlay_rect(vr, Some(sr), 1.25).unwrap();
        assert_eq!(rect, (465, 417, 1113, 86));
        assert_eq!(clip_edges, 0);
    }

    #[test]
    fn partially_clipped_video_flags_only_clipped_edges() {
        let sr = Bounds::new(point(px(300.), px(72.)), size(px(1028.), px(750.)));
        let vr_bottom = Bounds::new(point(px(372.), px(620.)), size(px(890.), px(380.)));
        let (rect, clip_edges) =
            compute_inline_video_overlay_rect(vr_bottom, Some(sr), 1.0).unwrap();
        assert_eq!(rect, (372, 620, 890, 202));
        assert_eq!(clip_edges, CLIP_BOTTOM);

        let vr_top = Bounds::new(point(px(372.), px(10.)), size(px(890.), px(380.)));
        let (rect_top, clip_top) =
            compute_inline_video_overlay_rect(vr_top, Some(sr), 1.0).unwrap();
        assert_eq!(rect_top, (372, 72, 890, 318));
        assert_eq!(clip_top, CLIP_TOP);
    }

    #[test]
    fn scrolled_out_of_viewport_returns_none() {
        let sr = Bounds::new(point(px(300.), px(72.)), size(px(1028.), px(750.)));
        let vr = Bounds::new(point(px(372.), px(800.)), size(px(890.), px(68.)));
        assert!(compute_inline_video_overlay_rect(vr, Some(sr), 1.0).is_none());
    }
}
