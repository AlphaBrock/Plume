//! 白板内容写回文档：按稳定 ID 找到目标、上传图床或存成本地 SVG、复制成图片。

use std::path::PathBuf;

use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::prelude::*;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, Window};

use crate::markdown::richtext::{LeafAddr, RichBlock, RichDoc, WhiteboardUploadFinish};
use crate::media::{image_cache, picgo, whiteboard_engine};
use crate::whiteboard::WbError;
use crate::whiteboard::codec::file::{self, SceneExtras};
use crate::whiteboard::codec::svg_embed;
use crate::whiteboard::core::model::Element;
use crate::whiteboard::platform as wb_platform;
use crate::whiteboard::render::measure;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::EditorViewMode;

use super::WhiteboardReturn;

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
    pub(super) fn tab_id(&self) -> u64 {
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
pub(super) fn relocate_uploaded_block(doc: &RichDoc, block_id: u64, code: &str) -> u64 {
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

    /// 图床模式保存：先同步写入内联块（文档立即变脏，未保存保护全部生效；上传失败时它就是降级结果），
    /// 再后台上传，成功后按块 ID 换成图片链接。`Image` 目标会先替换/紧随原图片写入内联块。
    pub(super) fn commit_whiteboard_via_picgo(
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
    pub(super) fn save_local_excalidraw_svg(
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
    let urls = upload_res.map_err(|e| WbError::PicGoFailed(e.to_string()))?;
    let url = urls.into_iter().next().ok_or(WbError::PicGoNoUrl)?;
    let pre_cached = image_cache::rasterize_svg_bytes_for_display(svg_str.as_bytes(), 760.0, 2.0)
        .ok()
        .map(|(cached, _, _)| cached);
    Ok((url, pre_cached))
}
