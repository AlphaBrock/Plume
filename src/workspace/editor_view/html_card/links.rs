//! 文档内链接的打开：文内标题锚点、外部网址、相对路径与本地文件。

use std::path::{Path, PathBuf};

use gpui_kit::{Context, Window};
use gpui_kit::base::text::editor_host::Caret;
use gpui_kit::component::WindowExt;
use gpui_kit::component::notification::Notification;

use crate::markdown::richtext::{LeafAddr, RichBlock};
use crate::platform;
use crate::storage::sidebar;
use crate::workspace::MarkdownWorkspace;
use crate::markdown::html_ast::{self, HtmlBlock, HtmlInline};
use crate::markdown::wikilink;

impl MarkdownWorkspace {
    /// 统一响应文档内链接点击（Markdown `Ctrl+点击`、浮动链接条「打开」按钮、HTML 块 `<a href>`）：
    /// - `#标题` 锚点：在当前文档 Markdown 标题与 HTML `<h1..h6>` 间平滑跳转；
    /// - `http://` / `https://` / `mailto:`：使用系统浏览器/邮件客户端打开；
    /// - 相对路径 / `file://` 本地文件：优先相对当前文档目录解析（回退工作区根目录），
    ///   Markdown 文档直接在 Plume 新标签页打开，目录在资源管理器打开，其余本地文件交由 Windows 默认关联程序打开。
    pub(in crate::workspace) fn open_document_link(
        &mut self,
        href: &str,
        base_dir: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trimmed = href.trim();
        if trimmed.is_empty() {
            return;
        }
        // 0. 双链 `[[文件名#标题]]`
        if let Some((target, heading)) = wikilink::parse_url(trimmed) {
            self.open_wiki_link(target, heading, window, cx);
            return;
        }

        // 1. 文内标题锚点 `#功能` / `#performance`
        if let Some(anchor) = trimmed.strip_prefix('#') {
            if let Some(target_idx) = self.heading_index(anchor) {
                let target = LeafAddr::Block(target_idx);
                self.place_caret(target, Caret::new(0), false);
                window.focus(&self.focus_handle, cx);
                self.smooth_scroll_to_leaf(target, window, cx);
                cx.notify();
            }
            return;
        }

        // 2. 外部网页或邮件协议链接
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
        {
            cx.open_url(trimmed);
            return;
        }

        // 3. 本地相对路径或 `file://` 路径
        let doc_dir = self
            .doc
            .file_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let effective_base = base_dir.or(doc_dir.as_deref());
        let resolved = resolve_local_link_path(
            trimmed,
            effective_base,
            self.folder_root.as_deref(),
        );
        let Some((candidate, fragment)) = resolved else {
            let path_label = trimmed.split_once('#').map_or(trimmed, |(p, _)| p);
            let msg = Self::locale(cx).format("link_target_not_found", "path", &path_label);
            window.push_notification(Notification::warning(msg), cx);
            return;
        };

        if candidate.is_dir() {
            platform::open_folder_in_explorer(&candidate);
            return;
        }

        let ext = candidate
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        let is_markdown = matches!(
            ext.as_deref(),
            Some("md" | "markdown" | "mdown" | "mkd")
        );
        if is_markdown {
            // 若指向的就是当前文件且带 `#anchor`，直接文内跳转
            if let Some(frag) = fragment.as_deref()
                && self
                    .doc
                    .file_path
                    .as_deref()
                    .is_some_and(|cur| sidebar::same_path(cur, &candidate))
            {
                self.open_document_link(&format!("#{frag}"), effective_base, window, cx);
                return;
            }
            self.open_link_target(candidate, fragment, window, cx);
        } else {
            #[cfg(windows)]
            if platform::is_dangerous_local_target(&candidate) {
                // 可执行/脚本/快捷方式或 UNC 网络共享绝不直接 ShellExecute 运行；本地文件仅在资源管理器定位，UNC 直接提示拦截
                let is_unc = candidate.to_string_lossy().starts_with(r"\\");
                if !is_unc {
                    platform::reveal_in_explorer(&candidate);
                }
                let name = candidate
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| candidate.to_string_lossy().into_owned());
                window.push_notification(
                    Notification::warning(Self::locale(cx).format("error_notice", "error", &name)),
                    cx,
                );
                return;
            }
            if !platform::open_local_path(&candidate) {
                platform::reveal_in_explorer(&candidate);
            }
        }
    }

    pub(in crate::workspace::editor_view) fn open_html_href(
        &mut self,
        href: &str,
        base_dir: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_document_link(href, base_dir, window, cx);
    }

    /// 链接里 `#` 后面的部分（可能带百分号编码）指向哪个标题
    pub(in crate::workspace) fn heading_index(&self, anchor: &str) -> Option<usize> {
        self.find_heading_index_by_anchor(&percent_decode_utf8(anchor))
            .or_else(|| self.find_heading_index_by_anchor(anchor))
    }

    fn find_heading_index_by_anchor(&self, raw_anchor: &str) -> Option<usize> {
        let target = slugify_heading_anchor(raw_anchor);
        if target.is_empty() {
            return None;
        }
        for (idx, block) in self.doc.blocks.iter().enumerate() {
            match block {
                RichBlock::Heading { content, .. } => {
                    let plain = content.plain_text();
                    if plain.trim().eq_ignore_ascii_case(raw_anchor.trim())
                        || slugify_heading_anchor(&plain) == target
                    {
                        return Some(idx);
                    }
                }
                RichBlock::HtmlBlock { html, .. } => {
                    let parsed = html_ast::parse_html_block(html);
                    if html_blocks_contain_heading_anchor(&parsed, raw_anchor, &target) {
                        return Some(idx);
                    }
                }
                _ => {}
            }
        }
        None
    }
}

fn html_blocks_contain_heading_anchor(
    blocks: &[HtmlBlock],
    raw_anchor: &str,
    target_slug: &str,
) -> bool {
    for b in blocks {
        match b {
            HtmlBlock::Heading { inlines, .. } => {
                let mut plain = String::new();
                for it in inlines {
                    if let HtmlInline::Text { text, .. } = it {
                        plain.push_str(text);
                    }
                }
                if plain.trim().eq_ignore_ascii_case(raw_anchor.trim())
                    || slugify_heading_anchor(&plain) == target_slug
                {
                    return true;
                }
            }
            HtmlBlock::Container { children, .. }
            | HtmlBlock::Blockquote { children }
            | HtmlBlock::Details { children, .. }
                if html_blocks_contain_heading_anchor(children, raw_anchor, target_slug) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

/// 将相对路径或 `file://` URL 解析为磁盘上实际存在的规范路径与可选 `#fragment`。
pub(super) fn resolve_local_link_path(
    raw_href: &str,
    base_dir: Option<&Path>,
    workspace_root: Option<&Path>,
) -> Option<(PathBuf, Option<String>)> {
    let (before_hash, fragment) = match raw_href.split_once('#') {
        Some((p, f)) => (p, (!f.is_empty()).then(|| percent_decode_utf8(f))),
        None => (raw_href, None),
    };
    let before_query = before_hash.split_once('?').map_or(before_hash, |(p, _)| p);
    let stripped = if let Some(rest) = before_query
        .strip_prefix("file:///")
        .or_else(|| before_query.strip_prefix("FILE:///"))
    {
        rest
    } else if let Some(rest) = before_query
        .strip_prefix("file://")
        .or_else(|| before_query.strip_prefix("FILE://"))
    {
        rest
    } else {
        before_query
    };
    if stripped.is_empty() {
        return None;
    }

    let decoded = percent_decode_utf8(stripped);
    let mut raw_variants: Vec<&str> = vec![decoded.as_str()];
    if stripped != decoded.as_str() {
        raw_variants.push(stripped);
    }

    for variant in raw_variants {
        let normalized = variant.replace('/', "\\");
        let p = Path::new(&normalized);
        if p.is_absolute() && p.exists() {
            return Some((clean_resolved_path(p), fragment));
        }
        if let Some(dir) = base_dir {
            let cand = dir.join(p);
            if cand.exists() {
                return Some((clean_resolved_path(&cand), fragment));
            }
        }
        if let Some(root) = workspace_root {
            let cand = root.join(p);
            if cand.exists() {
                return Some((clean_resolved_path(&cand), fragment));
            }
        }
    }
    None
}

fn clean_resolved_path(path: &Path) -> PathBuf {
    match std::fs::canonicalize(path) {
        Ok(canon) => {
            let s = canon.to_string_lossy();
            if let Some(rest) = s
                .strip_prefix(r"\\?\UNC\")
                .or_else(|| s.strip_prefix(r"\\?\unc\"))
            {
                PathBuf::from(format!(r"\\{rest}"))
            } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
                PathBuf::from(stripped)
            } else {
                canon
            }
        }
        Err(_) => path.to_path_buf(),
    }
}

pub(super) fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn slugify_heading_anchor(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.trim().chars() {
        if ch.is_whitespace() || ch == '-' {
            out.push('-');
        } else if ch.is_alphanumeric() || ch == '_' || !ch.is_ascii() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}
