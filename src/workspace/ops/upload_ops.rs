//! 图片上传：排队调用 PicGo、换成图床地址、取消和重试、对已有本地图手动上传，以及清理粘贴图的本地副本。
//! 图上的样子见 `overlays/upload_layer.rs`，状态见 `substates/image_uploads.rs`。

use std::fs;
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Window};

use crate::markdown::html_ast::image_srcs;
use crate::markdown::parse_fence_open;
use crate::markdown::richtext::{LeafAddr, RichDoc};
use crate::media::image_cache;
use crate::media::picgo::{self, UploadError, UploadErrorKind};
use crate::storage::fileio;
use crate::ui::i18n::Locale;
use crate::ui::motion;
use crate::workspace::MarkdownWorkspace;
use crate::workspace::chrome::menu::MenuEntry;
use crate::workspace::substates::{AutoUpload, BatchResult, ImageUpload, SHOW_DELAY, UploadOrigin, UploadPhase};
use crate::workspace::types::{EditorViewMode, SettingsPage, UploadCleanup, action_button};

/// 传完后隔多久去看一次图床地址能不能打开：有的图床要过一会儿才能访问
const VERIFY_DELAYS: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(10), Duration::from_secs(60)];
/// 通知和悬停提示里的失败原因最多显示这么多字
const MAX_REASON_CHARS: usize = 160;

struct UploadNotice;
struct UploadSetupNotice;

pub(in crate::workspace) fn upload_reason(locale: Locale, error: &UploadError) -> String {
    match error.kind {
        UploadErrorKind::NotFound => locale.text("upload_reason_not_found").to_string(),
        UploadErrorKind::NotRunning => locale.text("upload_reason_not_running").to_string(),
        UploadErrorKind::ServerOff => locale.text("upload_reason_server_off").to_string(),
        UploadErrorKind::Timeout => locale.text("upload_reason_timeout").to_string(),
        UploadErrorKind::MissingFile => locale.text("upload_reason_missing_file").to_string(),
        UploadErrorKind::Rejected => {
            let detail: String = error.detail.trim().chars().take(MAX_REASON_CHARS).collect();
            locale.format("upload_reason_rejected", "error", &detail)
        }
    }
}

/// 源码里的代码：围栏代码块整段，和一行之内的行内代码
fn code_ranges(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut fence: Option<(char, usize, usize)> = None;
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let start = at;
        at += line.len();
        // 引用里的围栏前面带着 `>`
        let body = line.trim_start_matches([' ', '\t', '>']).trim_end();
        if let Some((ch, len, from)) = fence {
            if body.len() >= len && body.chars().all(|c| c == ch) {
                out.push(from..at);
                fence = None;
            }
            continue;
        }
        if let Some((ch, len, _)) = parse_fence_open(body) {
            fence = Some((ch, len, start));
            continue;
        }
        let mut from = 0;
        while let Some(open) = line[from..].find('`').map(|rel| from + rel) {
            let ticks = line[open..].bytes().take_while(|&b| b == b'`').count();
            let mut next = open + ticks;
            let mut look = next;
            while let Some(close) = line[look..].find('`').map(|rel| look + rel) {
                let run = line[close..].bytes().take_while(|&b| b == b'`').count();
                look = close + run;
                if run == ticks {
                    out.push(start + open..start + look);
                    next = look;
                    break;
                }
            }
            from = next;
        }
    }
    out.extend(fence.map(|(.., from)| from..text.len()));
    out
}

/// 源码里写着 `url` 的图片地址，和换成 `new` 时各处该写的文字：Markdown 图片（写成 `<url>` 的连同尖括号，
/// 后面带标题的也算）和 HTML 的 `<img>`。代码里的不算
fn source_image_edits(text: &str, url: &str, new: &str) -> Vec<(Range<usize>, String)> {
    let ends_here = |at: usize| text[at..].starts_with([')', ' ', '\t', '\n', '\r']);
    let bare = if new.contains([' ', '(', ')']) { format!("<{new}>") } else { new.to_string() };
    let markdown = [format!("]({url}"), format!("](<{url}>")]
        .into_iter()
        .flat_map(|needle| {
            text.match_indices(&needle).map(|(at, _)| at + 2..at + needle.len()).collect::<Vec<_>>()
        })
        .filter(|range| ends_here(range.end))
        .map(|range| (range, bare.clone()));
    let code = code_ranges(text);
    let mut found: Vec<_> = markdown.filter(|(range, _)| !code.iter().any(|c| c.contains(&range.start))).collect();
    // 代码里的尖括号会打乱标签的首尾，所以只看代码之间的文字
    let starts = std::iter::once(0).chain(code.iter().map(|c| c.end));
    let ends = code.iter().map(|c| c.start).chain([text.len()]);
    for (start, end) in starts.zip(ends) {
        for src in image_srcs(&text[start..end]).into_iter().filter(|src| src.url == url) {
            found.push((start + src.range.start..start + src.range.end, src.written(new)));
        }
    }
    found.sort_by_key(|(range, _)| range.start);
    found
}

impl MarkdownWorkspace {
    // ---- 排队和结果 ----

    fn queue_upload(
        &mut self,
        tab_id: u64,
        url: String,
        path: PathBuf,
        origin: UploadOrigin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.image_uploads.push(tab_id, url, path, origin).is_none() {
            return;
        }
        self.pump_uploads(window, cx);
        // 到了该显示的时候重画一次；已经传完就什么都不会画
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHOW_DELAY + Duration::from_millis(10)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    /// 刚插入的图按「插入后上传」自动排队。`owns_copy`：本地文件是 Plume 为粘贴的图存的
    pub(in crate::workspace) fn upload_inserted_image(
        &mut self,
        url: String,
        path: PathBuf,
        owns_copy: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab_id = self.active_tab_id();
        self.queue_upload(tab_id, url.clone(), path, UploadOrigin::Insert, window, cx);
        if let Some(item) = self.image_uploads.find_mut(tab_id, &url) {
            item.owns_copy |= owns_copy;
        }
    }

    fn pump_uploads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (id, path) = loop {
            let Some((id, path)) = self.image_uploads.start_next() else {
                return;
            };
            // 排队时图被删了或地址被改了，就不传了
            let still_there = self.image_uploads.get(id).is_some_and(|u| self.tab_has_image(u.tab_id, &u.url, cx));
            if still_there {
                break (id, path);
            }
            self.image_uploads.note_auto(id, None);
            self.discard_upload(id);
        };
        let picgo_path = self.prefs.picgo_path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { picgo::upload_image(&picgo_path, &path) }).await;
            let _ = this.update_in(cx, |this, window, cx| this.finish_upload(id, result, window, cx));
        })
        .detach();
    }

    fn finish_upload(
        &mut self,
        id: u64,
        result: Result<String, UploadError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 已取消或标签已关：丢掉结果，本地图原样留着
        if let Some(item) = self.image_uploads.get(id) {
            let (tab_id, url, origin) = (item.tab_id, item.url.clone(), item.origin);
            let (path, owns_copy) = (item.path.clone(), item.owns_copy);
            let ok = match result {
                Ok(raw_url) => {
                    let new_url =
                        if self.prefs.image_escape_url { picgo::escape_markdown_image_url(&raw_url) } else { raw_url };
                    self.image_uploads.note_auto(id, Some(new_url.clone()));
                    let replaced = self.apply_uploaded_url(tab_id, &url, &new_url, origin, window, cx);
                    if replaced {
                        if owns_copy {
                            self.verify_then_clean_up(tab_id, path, url, new_url.clone(), cx);
                        }
                        self.fade_out_upload(id, new_url, cx);
                    } else {
                        self.discard_upload(id);
                    }
                    replaced.then_some(true)
                }
                Err(_) if !self.tab_has_image(tab_id, &url, cx) => {
                    self.image_uploads.note_auto(id, None);
                    self.discard_upload(id);
                    None
                }
                Err(error) => {
                    // PicGo 没起来，排在后面的也传不了：一起报失败，不让每张都再等一遍
                    if error.kind == UploadErrorKind::NotRunning {
                        self.fail_queued(&error, window, cx);
                    }
                    self.fail_upload(id, error, window, cx);
                    Some(false)
                }
            };
            if let (UploadOrigin::Batch(batch), Some(ok)) = (origin, ok) {
                self.image_uploads.count_in_batch(batch, ok);
            }
        }
        self.settle_uploads(window, cx);
    }

    /// 传下一张，并报告刚结束的批次
    fn settle_uploads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pump_uploads(window, cx);
        for result in self.image_uploads.finished_batches() {
            self.notify_batch(result, window, cx);
        }
        cx.notify();
    }

    fn discard_upload(&mut self, id: u64) {
        if let Some(thumb) = self.image_uploads.remove(id).and_then(|u| u.thumb) {
            image_cache::queue_drop_image(thumb);
        }
    }

    /// 地址已换成图床的：模糊图在新地址上淡出后再释放
    fn fade_out_upload(&mut self, id: u64, new_url: String, cx: &mut Context<Self>) {
        let on_screen = self
            .image_uploads
            .get(id)
            .is_some_and(|u| u.thumb.is_some() && u.tab_id == self.active_tab_id() && u.show_at <= Instant::now());
        let Some(item) = self.image_uploads.get_mut(id).filter(|_| on_screen && !cx.reduce_motion()) else {
            self.discard_upload(id);
            return;
        };
        (item.url, item.phase) = (new_url, UploadPhase::Done);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(motion::FADE_FAST + Duration::from_millis(60)).await;
            let _ = this.update(cx, |this, cx| {
                this.discard_upload(id);
                cx.notify();
            });
        })
        .detach();
    }

    fn fail_queued(&mut self, error: &UploadError, window: &mut Window, cx: &mut Context<Self>) {
        for id in self.image_uploads.queued() {
            let origin = self.image_uploads.get(id).map(|u| u.origin);
            self.fail_upload(id, error.clone(), window, cx);
            if let Some(UploadOrigin::Batch(batch)) = origin {
                self.image_uploads.count_in_batch(batch, false);
            }
        }
    }

    fn fail_upload(&mut self, id: u64, error: UploadError, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.image_uploads.get(id) else {
            return;
        };
        let (tab_id, in_batch) = (item.tab_id, matches!(item.origin, UploadOrigin::Batch(_)));
        let in_sight = self.upload_in_sight(item);
        let missing = error.kind == UploadErrorKind::NotFound;
        if let Some(item) = self.image_uploads.get_mut(id) {
            item.phase = UploadPhase::Failed(error);
            item.notified = !in_sight && !in_batch;
            item.thumb_requested.set(false);
            if let Some(thumb) = item.thumb.take() {
                image_cache::queue_drop_image(thumb);
            }
        }
        if missing {
            self.notify_picgo_missing(window, cx);
        } else if !in_sight && !in_batch {
            self.notify_failed(tab_id, window, cx);
        }
    }

    // ---- 文档里的地址 ----

    fn tab_base_dir(&self, tab_id: u64) -> Option<PathBuf> {
        let ix = self.tabs.iter().position(|t| t.id == tab_id)?;
        let dir = self.tab_doc(ix).file_path.as_ref().and_then(|p| p.parent().map(PathBuf::from));
        dir.or_else(|| self.folder_root.clone())
    }

    fn tab_has_image(&self, tab_id: u64, url: &str, cx: &App) -> bool {
        let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return false;
        };
        if ix == self.active_tab && self.source_editor_live() {
            return !source_image_edits(&self.source_editor.read(cx).text().to_string(), url, "").is_empty();
        }
        self.tab_doc(ix).image_urls().iter().any(|u| u == url)
    }

    /// 把那个标签里的本地地址换成图床地址，返回是否真的换到了。
    /// 插入时的自动上传不单独占一步撤销；手动上传可以撤销，同一批里连续换的并成一步
    fn apply_uploaded_url(
        &mut self,
        tab_id: u64,
        old: &str,
        new: &str,
        origin: UploadOrigin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // 图已经解码好了，换地址后直接用它，不用等下载
        image_cache::reuse_cached_image(old, self.tab_base_dir(tab_id).as_deref(), new);
        let is_active = self.active_tab_id() == tab_id;
        if is_active && self.source_editor_live() {
            let found = source_image_edits(&self.source_editor.read(cx).text().to_string(), old, new);
            let any = !found.is_empty();
            self.replace_in_source(found, window, cx);
            return any;
        }
        if is_active {
            self.sync_doc_cursor();
        }
        let last_revision = match origin {
            UploadOrigin::Batch(batch) => self.image_uploads.batch_revision(batch),
            _ => None,
        };
        let mut caret = if is_active { self.caret_marks() } else { Vec::new() };
        let Some((_, doc)) = self.tab_doc_mut_by_id(tab_id) else {
            return false;
        };
        let undoable = !matches!(origin, UploadOrigin::Insert);
        let Some(revision) = replace_url_in_doc(doc, old, new, undoable, last_revision, &mut caret) else {
            return false;
        };
        self.restore_caret_marks(&caret);
        if let UploadOrigin::Batch(batch) = origin {
            self.image_uploads.set_batch_revision(batch, revision);
        }
        if is_active {
            if self.selected_image_info().is_some_and(|(.., url)| url == new) {
                let url = new.to_string();
                self.with_sync_suppressed(|this| {
                    this.image_url_input.update(cx, |s, cx| s.set_value(url, window, cx));
                });
            }
            self.refresh_search(cx);
        }
        true
    }

    /// 光标、选区锚点、输入法正在组字的首尾，都换算成所在文字的源码偏移
    fn caret_marks(&self) -> Vec<(LeafAddr, usize)> {
        let Some(head) = self.cursor_leaf else {
            return Vec::new();
        };
        let anchor = self.anchor_leaf.unwrap_or(head);
        let marked = self.ime_marked_range.clone();
        [(head, self.cursor_head.index), (anchor, self.cursor_anchor)]
            .into_iter()
            .chain(marked.into_iter().flat_map(|r| [(head, r.start), (head, r.end)]))
            .map(|(leaf, at)| (leaf, self.doc.leaf_rich_text(leaf).map_or(at, |rt| rt.to_src(at, false))))
            .collect()
    }

    /// 前面的地址变长变短之后，光标等仍在原来的字旁边
    fn restore_caret_marks(&mut self, marks: &[(LeafAddr, usize)]) {
        let shown: Vec<usize> = marks
            .iter()
            .map(|&(leaf, at)| self.doc.leaf_rich_text(leaf).map_or(at, |rt| rt.to_disp(at)))
            .collect();
        if let [head, anchor, marked @ ..] = shown.as_slice() {
            (self.cursor_head.index, self.cursor_anchor) = (*head, *anchor);
            if let [start, end] = marked {
                self.ime_marked_range = Some(*start..*end);
            }
        }
    }

    /// 撤销或重做把自动上传过的图带回了本地地址：再换成图床的，不另占一步撤销
    pub(in crate::workspace) fn restore_auto_uploads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab_id = self.active_tab_id();
        if self.image_uploads.autos_in(tab_id).next().is_none() {
            return;
        }
        let shown = self.doc.image_urls();
        let back: Vec<AutoUpload> =
            self.image_uploads.autos_in(tab_id).filter(|auto| shown.contains(&auto.url)).cloned().collect();
        for AutoUpload { url, path, owns_copy, remote, .. } in back {
            match remote {
                Some(remote) => {
                    if self.apply_uploaded_url(tab_id, &url, &remote, UploadOrigin::Insert, window, cx) && owns_copy {
                        self.verify_then_clean_up(tab_id, path, url, remote, cx);
                    }
                }
                None => self.upload_inserted_image(url, path, owns_copy, window, cx),
            }
        }
    }

    /// 在源码区逐处替换，从后往前换，光标和滚动位置不动
    pub(in crate::workspace) fn replace_in_source(
        &mut self,
        found: Vec<(Range<usize>, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.source_editor.update(cx, |editor, cx| {
            for (Range { start, end }, new) in found.into_iter().rev() {
                let new_end = start + new.len();
                let user = editor.selections();
                editor.set_selected_range(start..end, cx);
                editor.replace(new, window, cx);
                let shift = |at: usize| if at >= end { at - end + new_end } else { at.min(new_end) };
                let moved = user.into_iter().map(|(r, reversed)| (shift(r.start)..shift(r.end), reversed)).collect();
                editor.set_selections(moved, cx);
            }
        });
    }

    // ---- 用户操作 ----

    /// 可以上传的本地图片：网络图、内嵌图和白板（有自己的上传）都不算
    fn is_uploadable(&self, url: &str) -> bool {
        !image_cache::is_remote_uri(url) && !url.starts_with("data:") && !self.is_whiteboard_image(url)
    }

    /// 图片右键菜单里和上传有关的几项，随这张图的状态变化
    pub(in crate::workspace) fn upload_menu_entries(&self, locale: Locale, url: &str) -> Vec<MenuEntry> {
        if !self.is_uploadable(url) {
            return Vec::new();
        }
        let upload = |label: &'static str| {
            let url = url.to_string();
            MenuEntry::item(label, move |this, window, cx| this.upload_image(url.clone(), window, cx))
                .icon("icons/cloud-upload.svg", None)
        };
        let Some(item) = self.image_uploads.find(self.active_tab_id(), url) else {
            let path = image_cache::resolve_local_image_path(url, self.asset_base_dir().as_deref());
            return vec![upload(locale.text("ctx_upload_image")).disabled(!path.is_some_and(|p| p.is_file()))];
        };
        let id = item.id;
        let forget = |label: &'static str, icon| {
            MenuEntry::item(label, move |this, window, cx| this.forget_upload(id, window, cx))
                .icon(icon, None)
        };
        match item.phase {
            UploadPhase::Queued | UploadPhase::Uploading => {
                vec![forget(locale.text("ctx_cancel_upload"), "icons/x.svg")]
            }
            UploadPhase::Failed(_) => {
                vec![
                    upload(locale.text("ctx_retry_upload")),
                    forget(locale.text("ctx_keep_local_image"), "icons/image.svg"),
                ]
            }
            UploadPhase::Done => Vec::new(),
        }
    }

    /// 上传当前文档里的一张本地图片，失败过的就是重试
    pub(in crate::workspace) fn upload_image(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = image_cache::resolve_local_image_path(&url, self.asset_base_dir().as_deref()) {
            let tab_id = self.active_tab_id();
            self.queue_upload(tab_id, url, path, UploadOrigin::Manual, window, cx);
            self.close_settled_notice(tab_id, window, cx);
        }
    }

    /// 取消上传，或去掉失败标记。已经发给 PicGo 的停不下来，只是不再理会结果
    fn forget_upload(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let image = self.image_uploads.get(id).map(|u| (u.tab_id, u.url.clone()));
        self.discard_upload(id);
        if let Some((tab_id, url)) = image {
            self.image_uploads.forget_auto(tab_id, &url);
            self.close_settled_notice(tab_id, window, cx);
        }
        self.settle_uploads(window, cx);
    }

    /// 失败的图都在图上处理掉了，就收起还挂着的「重试」通知
    fn close_settled_notice(&self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.image_uploads.failed_in(tab_id).is_empty() {
            window.remove_notification1::<UploadNotice>(tab_id, cx);
        }
    }

    /// 重试一个标签里失败的全部图片
    fn retry_failed_uploads(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        // 标签可能已经休眠，先切过去把文档载入
        if let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id)
            && ix != self.active_tab
        {
            self.switch_tab(ix, window, cx);
        }
        let failed: Vec<(String, PathBuf)> = self
            .image_uploads
            .failed_in(tab_id)
            .into_iter()
            .filter_map(|id| self.image_uploads.get(id).map(|u| (u.url.clone(), u.path.clone())))
            .collect();
        self.queue_batch(tab_id, failed, window, cx);
    }

    fn queue_batch(&mut self, tab_id: u64, images: Vec<(String, PathBuf)>, window: &mut Window, cx: &mut Context<Self>) {
        let batch = self.image_uploads.begin_batch(tab_id);
        for (url, path) in images {
            self.queue_upload(tab_id, url, path, UploadOrigin::Batch(batch), window, cx);
        }
    }

    /// 当前文档有没有可以上传的本地图片。源码区的内容还没解析，一律当作有
    pub(in crate::workspace) fn has_local_images(&self) -> bool {
        self.source_editor_live() || self.doc.image_urls().iter().any(|url| self.is_uploadable(url))
    }

    pub(in crate::workspace) fn upload_all_local_images(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let urls = if self.source_editor_live() {
            RichDoc::from_markdown(&self.current_markdown(cx), None).image_urls()
        } else {
            self.doc.image_urls()
        };
        let base_dir = self.asset_base_dir();
        let tab_id = self.active_tab_id();
        let mut images: Vec<(String, PathBuf)> = Vec::new();
        for url in urls {
            // 源码里引用式等认不出位置的写法换不了地址，就不传
            if self.is_uploadable(&url)
                && self.tab_has_image(tab_id, &url, cx)
                && !images.iter().any(|(seen, _)| *seen == url)
                && let Some(path) = image_cache::resolve_local_image_path(&url, base_dir.as_deref())
            {
                images.push((url, path));
            }
        }
        if images.is_empty() {
            window.push_notification(Notification::info(Self::locale(cx).text("upload_none_notice")), cx);
            return;
        }
        self.queue_batch(tab_id, images, window, cx);
    }

    /// 在后台给图上要显示的几张生成模糊小图
    pub(in crate::workspace) fn request_upload_thumbs(&mut self, ids: Vec<u64>, cx: &mut Context<Self>) {
        for id in ids {
            let Some(item) = self.image_uploads.get(id).filter(|u| !u.thumb_requested.replace(true)) else {
                continue;
            };
            let Some(cached) = image_cache::get_cached_image(&item.url, self.tab_base_dir(item.tab_id).as_deref())
            else {
                continue;
            };
            cx.spawn(async move |this, cx| {
                let thumb = cx.background_spawn(async move { image_cache::blurred_thumb(&cached) }).await;
                let _ = this.update(cx, |this, cx| {
                    let item = this.image_uploads.get_mut(id).filter(|u| u.is_active());
                    if let (Some(item), Some(thumb)) = (item, thumb) {
                        (item.thumb, item.translucent) = (Some(thumb.image), thumb.translucent);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    // ---- 提示 ----

    /// 图上看不到、或者一次传好几张时，状态栏显示还剩几张
    pub(in crate::workspace) fn upload_status_text(&self, locale: Locale) -> Option<String> {
        let count = self.image_uploads.active_in(self.active_tab_id());
        let visible_in_place = self.mode == EditorViewMode::Wysiwyg && count == 1;
        match count {
            0 => None,
            _ if visible_in_place => None,
            1 => Some(locale.format("upload_status_one", "count", &1)),
            n => Some(locale.format("upload_status", "count", &n)),
        }
    }

    fn upload_in_sight(&self, item: &ImageUpload) -> bool {
        item.tab_id == self.active_tab_id()
            && self.mode == EditorViewMode::Wysiwyg
            && !self.show_home
            && !self.document_covered()
            && self.image_in_viewport(item)
    }

    /// 失败的图不在眼前：用通知告诉用户，同一篇文档只留一条
    fn notify_failed(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let unseen: Vec<String> = self
            .image_uploads
            .iter()
            .filter(|u| u.tab_id == tab_id && u.notified)
            .filter_map(|u| match &u.phase {
                UploadPhase::Failed(error) => Some(upload_reason(locale, error)),
                _ => None,
            })
            .collect();
        let msg = match unseen.as_slice() {
            [] => return,
            [reason] => locale.format("upload_failed_notice", "reason", reason),
            many => failed_text(locale, many.len()),
        };
        self.push_retry_notice(tab_id, msg, locale.text("upload_retry"), window, cx);
    }

    fn push_retry_notice(
        &mut self,
        tab_id: u64,
        msg: String,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws = cx.entity().downgrade();
        let notice = Notification::error(msg).id1::<UploadNotice>(tab_id).items_center().action(move |_, _, cx| {
            let ws = ws.clone();
            action_button(("upload-retry", tab_id)).outline().label(label).on_click(cx.listener(
                move |this, _, window, cx| {
                    cx.stop_propagation();
                    let _ = ws.update(cx, |ws, cx| ws.retry_failed_uploads(tab_id, window, cx));
                    this.dismiss(window, cx);
                },
            ))
        });
        window.push_notification(notice, cx);
    }

    fn notify_batch(&mut self, result: BatchResult, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let BatchResult { tab_id, ok, failed } = result;
        if failed == 0 {
            let msg = match ok {
                1 => locale.format("upload_batch_done_one", "count", &1),
                n => locale.format("upload_batch_done", "count", &n),
            };
            window.push_notification(Notification::success(msg).id1::<UploadNotice>(tab_id), cx);
            return;
        }
        // 没有 PicGo 时已经有一条带「打开设置」的通知，再说几张失败没有用
        let no_picgo = |u: &ImageUpload| {
            u.tab_id == tab_id && matches!(&u.phase, UploadPhase::Failed(e) if e.kind == UploadErrorKind::NotFound)
        };
        if self.image_uploads.iter().any(no_picgo) {
            return;
        }
        let msg = if ok == 0 {
            failed_text(locale, failed)
        } else {
            locale.format("upload_batch_partial", "ok", &ok).replace("{failed}", &failed.to_string())
        };
        self.push_retry_notice(tab_id, msg, locale.text("upload_retry_failed"), window, cx);
    }

    fn notify_picgo_missing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = Self::locale(cx);
        let label = locale.text("upload_open_settings");
        let ws = cx.entity().downgrade();
        let notice = Notification::error(locale.text("upload_reason_not_found"))
            .id::<UploadSetupNotice>()
            .items_center()
            .action(move |_, _, cx| {
                let ws = ws.clone();
                action_button("upload-setup").outline().label(label).on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    let _ = ws.update(cx, |ws, cx| ws.open_settings_page(Some(SettingsPage::Image), window, cx));
                    this.dismiss(window, cx);
                }))
            });
        window.push_notification(notice, cx);
    }

    // ---- 粘贴图的本地副本 ----

    /// 确认图床上的图真的打得开，才把本地副本登记为可删。打不开就一直留着
    fn verify_then_clean_up(
        &mut self,
        tab_id: u64,
        path: PathBuf,
        url: String,
        remote: String,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            for delay in VERIFY_DELAYS {
                cx.background_executor().timer(delay).await;
                let remote = remote.clone();
                if cx.background_spawn(async move { image_cache::remote_image_opens(&remote) }).await {
                    let _ = this.update(cx, |this, _| {
                        if this.tabs.iter().any(|t| t.id == tab_id) {
                            let docs = Vec::new();
                            this.pending_upload_cleanup.borrow_mut().push(UploadCleanup { tab_id, path, url, docs });
                            this.note_cleanup_docs();
                        }
                    });
                    return;
                }
            }
        })
        .detach();
    }

    /// 标签关掉之前：作废它的上传、收起它的通知，并记下待清理的图属于哪个文件
    pub(in crate::workspace) fn release_tab_uploads(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.note_cleanup_docs();
        let tab_id = self.tabs[ix].id;
        let items = self.image_uploads.remove_tab(tab_id);
        if items.is_empty() {
            return;
        }
        window.remove_notification1::<UploadNotice>(tab_id, cx);
        for thumb in items.into_iter().filter_map(|item| item.thumb) {
            image_cache::queue_drop_image(thumb);
        }
        // 排在后面的别的标签的图接着传；等这个标签真正移除之后再做
        cx.spawn_in(window, async move |this, cx| {
            let _ = this.update_in(cx, |this, window, cx| this.settle_uploads(window, cx));
        })
        .detach();
    }

    /// 记下待清理的图所在的文档现在存在哪个文件（登记时、另存为后、删除前各记一次）
    pub(in crate::workspace) fn note_cleanup_docs(&self) {
        for item in self.pending_upload_cleanup.borrow_mut().iter_mut() {
            if let Some(ix) = self.tabs.iter().position(|t| t.id == item.tab_id)
                && let Some(path) = &self.tab_doc(ix).file_path
                && !item.docs.contains(path)
            {
                item.docs.push(path.clone());
            }
        }
    }

    /// 删除登记过的本地副本：平时只处理所属标签已经关掉的（标签还开着就可能被撤销回本地路径），
    /// `quitting` 时处理全部。任何打开的文档（含源码区当前内容、休眠标签的磁盘原文）或磁盘上的那篇文档
    /// 还引用它就保留：上传途中按过保存、关闭时又选了不保存，磁盘上写的仍是本地路径。
    pub(in crate::workspace) fn flush_upload_cleanup(&self, quitting: bool, cx: &App) {
        if self.pending_upload_cleanup.borrow().is_empty() {
            return;
        }
        self.note_cleanup_docs();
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
            remove_unused_copy(item, texts.get_or_insert_with(&mut collect_texts));
            false
        });
    }
}

/// 打开着的文档（`open_texts`）和磁盘上的那篇文档都不再写着本地地址，才删掉本地副本
fn remove_unused_copy(item: &UploadCleanup, open_texts: &[String]) {
    let uses = |text: &str| text.contains(item.url.as_str());
    // 磁盘上的文档读不出来，也当作还在用
    let saved_uses = |doc: &PathBuf| fileio::read(doc).map_or(true, |(text, _)| uses(&text));
    if !open_texts.iter().any(|text| uses(text)) && !item.docs.iter().any(saved_uses) {
        let _ = fs::remove_file(&item.path);
    }
}

/// 换掉文档里的图片地址，返回换完之后的文档版本；没找到返回 `None`。
/// `last_revision`：同一批上次换完之后的版本，中间没有别的修改就不另记一步撤销
fn replace_url_in_doc(
    doc: &mut RichDoc,
    old: &str,
    new: &str,
    undoable: bool,
    last_revision: Option<u64>,
    marks: &mut [(LeafAddr, usize)],
) -> Option<u64> {
    if !doc.image_urls().iter().any(|u| u == old) {
        return None;
    }
    if undoable && last_revision != Some(doc.revision) {
        doc.push_undo();
    }
    doc.replace_image_url(old, new, marks).then_some(doc.revision)
}

/// 只说几张失败（英文一张时用单数）
fn failed_text(locale: Locale, count: usize) -> String {
    match count {
        1 => locale.format("upload_failed_many_notice_one", "count", &1),
        n => locale.format("upload_failed_many_notice", "count", &n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_copy_is_deleted_only_when_no_document_points_at_it() {
        let dir = std::env::temp_dir().join(format!("plume-upload-cleanup-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("local.md"), "![image](C:/Pictures/shot.png)\n").unwrap();
        fs::write(dir.join("remote.md"), "![image](https://img.example/shot.png)\n").unwrap();
        let copy = dir.join("shot.png");
        let kept = |docs: &[&str], open_text: &str| {
            fs::write(&copy, b"png").unwrap();
            let docs = docs.iter().map(|name| dir.join(name)).collect();
            let item = UploadCleanup { tab_id: 1, path: copy.clone(), url: "C:/Pictures/shot.png".into(), docs };
            remove_unused_copy(&item, &[open_text.to_string()]);
            copy.exists()
        };
        assert!(kept(&["local.md"], ""), "上传中保存过、关闭时又选了不保存");
        assert!(kept(&["local.md", "remote.md"], ""), "另存为之前的旧文件还在用");
        assert!(kept(&["gone.md"], ""), "读不出来就当在用");
        assert!(kept(&["remote.md"], "![image](C:/Pictures/shot.png)"), "撤销回了本地路径，或别的标签在用");
        assert!(!kept(&["remote.md"], "![image](https://img.example/shot.png)"));
        assert!(!kept(&[], ""), "从没保存过的文档没有东西可引用");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn source_mode_swaps_only_the_pictures() {
        let swap = |text: &str| {
            let mut out = text.to_string();
            for (range, new) in source_image_edits(text, "C:/x.png", "https://i/x?a&b").into_iter().rev() {
                out.replace_range(range, &new);
            }
            out
        };
        assert_eq!(
            swap("![a](C:/x.png) `C:/x.png` (C:/x.png) ![b](<C:/x.png>) ![c](C:/x.png2) ![d](C:/x.png \"t\")"),
            "![a](https://i/x?a&b) `C:/x.png` (C:/x.png) ![b](https://i/x?a&b) ![c](C:/x.png2) ![d](https://i/x?a&b \"t\")"
        );
        assert_eq!(swap("<img src=\"C:/x.png\"> <img src=C:/x.png>"), "<img src=\"https://i/x?a&amp;b\"> <img src=\"https://i/x?a&amp;b\">");
        // 代码里写着同样的文字，一个字都不动
        for code in [
            "`![a](C:/x.png)`",
            "`` ` ![a](C:/x.png) `` 后",
            "`<img src=\"C:/x.png\">`",
            "```md\n![a](C:/x.png)\n<img src=\"C:/x.png\">\n```\n",
            "> ~~~~\n> ![a](C:/x.png)\n> ~~~\n> ![a](C:/x.png)\n> ~~~~\n",
            "```\n没有收尾 ![a](C:/x.png)",
        ] {
            assert_eq!(swap(code), code);
        }
        assert_eq!(swap("`Vec<T` <img src=C:/x.png>"), "`Vec<T` <img src=\"https://i/x?a&amp;b\">");
        assert_eq!(swap("```\na\n```\n单个 ` 不算 ![a](C:/x.png)"), "```\na\n```\n单个 ` 不算 ![a](https://i/x?a&b)");
    }

    #[test]
    fn manual_uploads_undo_and_a_batch_undoes_in_one_step() {
        let src = "![a](a.png) text ![a](a.png)\n\n| h |\n| --- |\n| ![b](b.png) |\n";
        let mut doc = RichDoc::from_markdown(src, None);
        let before = doc.to_markdown();
        assert_eq!(replace_url_in_doc(&mut doc, "missing.png", "https://i/x.png", true, None, &mut []), None);

        let first = replace_url_in_doc(&mut doc, "a.png", "https://i/a.png", true, None, &mut []);
        assert!(first.is_some());
        let second = replace_url_in_doc(&mut doc, "b.png", "https://i/b.png", true, first, &mut []);
        assert!(second.is_some());
        let after = doc.to_markdown();
        assert_eq!(after.matches("https://i/a.png").count(), 2);
        assert_eq!(after.matches("https://i/b.png").count(), 1);
        doc.undo().unwrap();
        assert_eq!(doc.to_markdown(), before);

        // 插入时的自动上传不占一步撤销
        let mut doc = RichDoc::from_markdown(src, None);
        replace_url_in_doc(&mut doc, "a.png", "https://i/a.png", false, None, &mut []).unwrap();
        assert!(doc.undo().is_none());
    }

    #[test]
    fn every_kind_of_failure_has_its_own_words() {
        use UploadErrorKind::*;
        for locale in [Locale::Chinese, Locale::English] {
            let mut seen: Vec<String> = [NotFound, NotRunning, ServerOff, Timeout, MissingFile, Rejected]
                .map(|kind| upload_reason(locale, &UploadError::new(kind, "Token expired")))
                .to_vec();
            assert!(seen[5].contains("Token expired"));
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), 6);
        }
        let long = upload_reason(Locale::English, &UploadError::new(Rejected, "x".repeat(5000)));
        assert!(long.chars().count() < 200);
    }
}
