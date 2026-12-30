//! 文档引用了哪些图片、公式和图表：关闭或切换标签后只留下当前文档用得到的媒体缓存。

use std::collections::HashSet;
use std::path::Path;

use gpui_kit::Window;

use crate::markdown::richtext::{RichBlock, RichDoc};
use crate::media::{image_cache, mermaid_engine, video_player};
use crate::workspace::MarkdownWorkspace;
use crate::workspace::types::EditorViewMode;

impl MarkdownWorkspace {
    /// 关标签加载下一标签前，按即将激活的 `tabs[next]` 预先裁剪媒体缓存（若目标为延迟加载态则立刻清零旧缓存）。
    pub(super) fn reclaim_media_for_tab_index(&self, next_ix: usize, window: &mut Window) {
        let Some(tab) = self.tabs.get(next_ix) else {
            self.reclaim_closed_doc_media(true, window);
            return;
        };
        if tab.is_lazy() {
            self.reclaim_closed_doc_media(true, window);
            return;
        }
        self.prune_media_to_doc(&tab.doc, window);
    }

    /// 关闭或替换文档后即时回收不再被当前活动文档引用的图片、Mermaid/公式、白板、视频封面与 GPU 纹理。
    /// 堆压缩与 DXGI Trim 交由动画安全静默调度器延迟执行，不在关标签动画首帧阻塞 UI 线程。
    pub(in crate::workspace) fn reclaim_closed_doc_media(
        &self,
        clear_all: bool,
        window: &mut Window,
    ) {
        if clear_all {
            image_cache::clear_memory_cache();
            mermaid_engine::clear_memory_caches();
            crate::media::whiteboard_engine::clear_memory_caches();
            video_player::clear_memory_cache();
            crate::markdown::highlight::clear_cache();
            crate::markdown::highlight::release_engine();
            image_cache::drain_dropped_images(window);
            return;
        }
        self.prune_media_to_doc(&self.doc, window);
    }

    /// 仅保留单个文档（通常是当前活动标签）引用的媒体缓存，精准裁剪其余文档的图片/Mermaid/公式/白板/视频。
    fn prune_media_to_doc(&self, doc: &RichDoc, window: &mut Window) {
        let base_dir = doc
            .file_path
            .as_deref()
            .and_then(Path::parent)
            .or(self.folder_root.as_deref());
        let mut refs = DocMediaRefs {
            has_code_highlight: self.mode != EditorViewMode::Wysiwyg,
            ..Default::default()
        };
        collect_doc_media_refs(
            doc,
            base_dir,
            image_cache::is_dark_mode(),
            crate::whiteboard::platform::hand_font_epoch(),
            &mut refs,
        );
        image_cache::prune_memory_cache_keeping(&refs.images);
        mermaid_engine::prune_mermaid_keeping(&refs.mermaid_sources);
        mermaid_engine::prune_math_keeping(&refs.math_keys);
        crate::media::whiteboard_engine::prune_memory_caches_keeping(&refs.whiteboard_sources);
        video_player::prune_memory_cache_keeping(&refs.videos);
        if !refs.has_code_highlight {
            crate::markdown::highlight::clear_cache();
            crate::markdown::highlight::release_engine();
        }
        image_cache::drain_dropped_images(window);
    }
}

#[derive(Default)]
pub(super) struct DocMediaRefs {
    pub(super) images: HashSet<String>,
    mermaid_sources: HashSet<u64>,
    math_keys: HashSet<u64>,
    whiteboard_sources: HashSet<u64>,
    videos: HashSet<String>,
    has_code_highlight: bool,
}

/// 扫描行内 Markdown 文本中真实配对的 `$...$` / `$$...$$` 数学公式并收集其缓存键，
/// 避免把普通货币金额（如 `$100`）或环境变量（如 `$PATH`）误判为公式而锁死公式缓存。
pub(super) fn collect_inline_math_keys(src: &str, math_keys: &mut HashSet<u64>) {
    if !src.contains('$') {
        return;
    }
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut in_code_ticks = 0usize;
    while i < len {
        let b = bytes[i];
        if b == b'\\' && in_code_ticks == 0 {
            i += 2;
            continue;
        }
        if b == b'`' {
            let start = i;
            while i < len && bytes[i] == b'`' {
                i += 1;
            }
            let count = i - start;
            if in_code_ticks == 0 {
                in_code_ticks = count;
            } else if in_code_ticks == count {
                in_code_ticks = 0;
            }
            continue;
        }
        if in_code_ticks == 0 && b == b'$' {
            let is_display = i + 1 < len && bytes[i + 1] == b'$';
            let delim = if is_display { 2 } else { 1 };
            let content_start = i + delim;
            if content_start >= len {
                break;
            }
            // 单 `$` 行内公式起始紧跟空白时不成立（如 "$ 100 and $ 200"）
            if !is_display && bytes[content_start].is_ascii_whitespace() {
                i += 1;
                continue;
            }
            let mut j = content_start;
            let mut found_end = None;
            while j < len {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if is_display {
                    if j + 1 < len && bytes[j] == b'$' && bytes[j + 1] == b'$' {
                        found_end = Some(j);
                        break;
                    }
                } else if bytes[j] == b'`' || bytes[j] == b'\n' {
                    break;
                } else if bytes[j] == b'$' {
                    if j > content_start
                        && !bytes[j - 1].is_ascii_whitespace()
                        && bytes.get(j + 1).is_none_or(|c| !c.is_ascii_digit())
                    {
                        found_end = Some(j);
                    }
                    break;
                }
                j += 1;
            }
            if let Some(end) = found_end {
                let inner = src[content_start..end].trim();
                if !inner.is_empty() {
                    math_keys.insert(mermaid_engine::math_cache_key(inner, is_display));
                }
                i = end + delim;
                continue;
            }
            i += delim;
            continue;
        }
        i += 1;
    }
}

/// 收集单个已加载文档引用的全部图片、Mermaid、公式、白板、视频缓存键及代码高亮需求，
/// 供关闭或切换标签后按精确引用集合裁剪内存缓存。
pub(super) fn collect_doc_media_refs(
    doc: &RichDoc,
    base_dir: Option<&Path>,
    dark: bool,
    whiteboard_font_epoch: u64,
    refs: &mut DocMediaRefs,
) {
    for block in doc.blocks.iter().filter(|b| b.is_carousel()) {
        if let RichBlock::CodeBlock { code, .. } = block {
            for page in crate::markdown::carousel::pages(code) {
                collect_doc_media_refs(&RichDoc::from_markdown(page, None), base_dir, dark, whiteboard_font_epoch, refs);
            }
        }
    }
    let mut record_url = |url: &str| {
        if !url.is_empty() {
            refs.images.insert(image_cache::cache_key_for_uri(url, base_dir));
        }
    };
    for block in &doc.blocks {
        if let Some(vsrc) = block.video_src()
            && !vsrc.is_empty()
        {
            refs.videos
                .insert(video_player::cache_key_for_uri(&vsrc, base_dir));
        }
        match block {
            RichBlock::CodeBlock { lang, code, .. } if lang.trim().eq_ignore_ascii_case("mermaid") => {
                refs.mermaid_sources
                    .insert(mermaid_engine::mermaid_source_key(code, dark));
            }
            RichBlock::CodeBlock { code, .. } if block.is_whiteboard() => {
                refs.whiteboard_sources.insert(
                    crate::media::whiteboard_engine::compute_source_key(
                        code,
                        dark,
                        whiteboard_font_epoch,
                    ),
                );
            }
            RichBlock::CodeBlock { .. }
            | RichBlock::Frontmatter { .. }
            | RichBlock::Definition { .. } => {
                refs.has_code_highlight = true;
            }
            RichBlock::MathBlock { tex, .. } => {
                refs.math_keys
                    .insert(mermaid_engine::math_cache_key(tex.trim(), true));
                refs.has_code_highlight = true;
            }
            RichBlock::HtmlBlock { html, .. } => {
                refs.has_code_highlight = true;
                let parsed = crate::markdown::html_ast::parse_html_block(html);
                collect_html_block_img_urls(&parsed, &mut record_url);
            }
            RichBlock::Table { headers, rows, .. } => {
                for cell in headers.iter().chain(rows.iter().flatten()) {
                    collect_inline_math_keys(cell.src(), &mut refs.math_keys);
                    if !cell.facts().has_async {
                        continue;
                    }
                    for url in cell.image_urls() {
                        record_url(&url);
                    }
                }
            }
            other => {
                if let Some(rt) = other.rich_text() {
                    collect_inline_math_keys(rt.src(), &mut refs.math_keys);
                    // 源码里根本没有图片写法（`![` / `<img`）的段落不做行内解析：
                    // image_urls 会为每段建出并常驻完整的行内视图，5 MB 文档在 UI 线程上要花近 1 秒
                    if !rt.facts().has_async {
                        continue;
                    }
                    for url in rt.image_urls() {
                        record_url(&url);
                    }
                }
            }
        }
    }
}

fn collect_html_inline_img_urls(
    inlines: &[crate::markdown::html_ast::HtmlInline],
    record: &mut impl FnMut(&str),
) {
    for item in inlines {
        if let crate::markdown::html_ast::HtmlInline::Image { img, .. } = item {
            record(&img.src);
            if let Some(d) = img.dark_src.as_deref() {
                record(d);
            }
            if let Some(l) = img.light_src.as_deref() {
                record(l);
            }
        }
    }
}

fn collect_html_block_img_urls(
    blocks: &[crate::markdown::html_ast::HtmlBlock],
    record: &mut impl FnMut(&str),
) {
    use crate::markdown::html_ast::HtmlBlock;
    for b in blocks {
        match b {
            HtmlBlock::Heading { inlines, .. } | HtmlBlock::Paragraph { inlines, .. } => {
                collect_html_inline_img_urls(inlines, record);
            }
            HtmlBlock::Container { children, .. } | HtmlBlock::Blockquote { children } => {
                collect_html_block_img_urls(children, record);
            }
            HtmlBlock::Details { summary, children, .. } => {
                collect_html_inline_img_urls(summary, record);
                collect_html_block_img_urls(children, record);
            }
            HtmlBlock::List { items, .. } => {
                for item in items {
                    collect_html_block_img_urls(item, record);
                }
            }
            HtmlBlock::DefinitionList { items } => {
                for (dt, dd) in items {
                    collect_html_inline_img_urls(dt, record);
                    collect_html_block_img_urls(dd, record);
                }
            }
            HtmlBlock::Table { caption, rows } => {
                if let Some(cap) = caption {
                    collect_html_inline_img_urls(cap, record);
                }
                for row in rows {
                    for cell in row {
                        collect_html_inline_img_urls(&cell.inlines, record);
                    }
                }
            }
            HtmlBlock::Pre { .. }
            | HtmlBlock::Progress { .. }
            | HtmlBlock::MediaLink { .. }
            | HtmlBlock::HorizontalRule => {}
        }
    }
}
