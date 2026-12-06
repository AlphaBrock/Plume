//! 本地图片/视频选择与缓存、外部文件拖放处理及行内 WebView2 视频播放器位置同步。

use super::super::*;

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
        if let Some(root) = storage::media_library_root(kind) {
            if source.starts_with(&root) && source.is_file() {
                return (source.to_path_buf(), storage::markdown_abs_path(source));
            }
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

    pub(in crate::workspace) fn insert_image_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let alt = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("image")
            .to_string();
        let (stored_path, display_path) =
            self.cache_and_format_media_path(storage::MediaKind::Image, &path);
        // 小于 4MB 的本地图片当场解码入缓存，拖拽/粘贴后零闪烁瞬时渲染
        if fs::metadata(&stored_path).is_ok_and(|m| m.len() <= 4 * 1024 * 1024) {
            if let Ok(bytes) = fs::read(&stored_path) {
                if let Ok(cached) =
                    image_cache::decode_image_bytes(&bytes, stored_path.to_str())
                {
                    let base_dir = self.asset_base_dir();
                    image_cache::seed_cached_image(&display_path, base_dir.as_deref(), cached);
                }
            }
        }
        self.insert_image_raw(alt, display_path, window, cx);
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
            if crate::markdown::richtext::is_image_extension(ext) {
                images.push(p.clone());
            } else if crate::markdown::richtext::is_video_extension(ext) {
                videos.push(p.clone());
            }
        }
        let locale = Self::locale(cx);
        if let Some(dir) = dirs.into_iter().next() {
            self.switch_workspace(dir, cx);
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
            let notice = if vid_count > 0 && img_count == 0 {
                locale.text("video_inserted_notice")
            } else {
                locale.text("image_pasted_notice")
            };
            window.push_notification(Notification::success(notice), cx);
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
            || self.mode != EditorViewMode::Wysiwyg
            || self.command_palette.is_some()
            || self.slash_menu.is_some()
            || self.block_menu.is_some()
            || self.emoji_picker.is_some()
            || self.fence_menu.is_some()
            || self.editing_code_lang_id.is_some()
            || self.table_resize_block_id.is_some()
            || self.find_open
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
            let snippet = format!("![{alt}]({url})");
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
