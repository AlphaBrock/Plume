//! 三种导出共用的取图规则：哪些本地图片可以放进导出文件，没放进去的记下来好告诉用户。

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::media::image_cache;
use crate::storage::media_library::{MediaKind, media_library_root};
use crate::ui::i18n::Locale;

/// 单张图片的大小上限，再大就不放进导出文件
const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Clone, Copy)]
pub struct ExportScope<'a> {
    /// 文档所在目录，相对路径从这里找
    pub base_dir: Option<&'a Path>,
    /// 另外允许取图的目录：打开的工作区、用户设置的图片目录
    pub extra_roots: &'a [PathBuf],
    pub locale: Locale,
    /// 因为目录或大小限制没放进去的图片
    pub skipped: Option<&'a RefCell<BTreeSet<PathBuf>>>,
}

impl<'a> ExportScope<'a> {
    #[cfg(test)]
    pub fn new(base_dir: Option<&'a Path>) -> Self {
        Self { base_dir, extra_roots: &[], locale: Locale::Chinese, skipped: None }
    }

    /// 文档可能来自别人：只收文档目录、工作区和 Plume 自己存图的目录里的文件，
    /// 免得借一句 `<img src>` 就把电脑上别处的图片带进要发出去的文件。
    fn allows(&self, path: &Path) -> bool {
        let Ok(path) = fs::canonicalize(path) else {
            return false;
        };
        let within = |root: &Path| fs::canonicalize(root).is_ok_and(|root| path.starts_with(root));
        self.base_dir.is_some_and(within)
            || self.extra_roots.iter().any(|root| within(root))
            || crate::storage::data_dir().is_some_and(|root| within(&root))
            || media_library_root(MediaKind::Image).is_some_and(|root| within(&root))
    }

    /// 读出文档里引用的本地图片；远程地址、找不到的、不许取的、不是图片的都返回 None。
    pub fn read_image(&self, raw_src: &str) -> Option<(PathBuf, Vec<u8>)> {
        let path = image_cache::resolve_local_image_path(raw_src, self.base_dir)?;
        let size = fs::metadata(&path).ok()?.len();
        if size > MAX_IMAGE_BYTES || !self.allows(&path) {
            if let Some(skipped) = self.skipped {
                skipped.borrow_mut().insert(path);
            }
            return None;
        }
        let bytes = fs::read(&path).ok()?;
        let is_image = image::guess_format(&bytes).is_ok() || looks_like_svg_bytes(&bytes);
        is_image.then_some((path, bytes))
    }
}

pub(super) fn looks_like_svg_bytes(bytes: &[u8]) -> bool {
    let prefix = &bytes[..bytes.len().min(4096)];
    let text = String::from_utf8_lossy(prefix);
    let lower = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}').to_ascii_lowercase();
    (lower.starts_with("<svg") || lower.starts_with("<?xml") || lower.starts_with("<!doctype svg")) && lower.contains("<svg")
}

/// 图片没有说明文字时，拿文件名当说明
pub(super) fn file_name_of(raw_src: &str) -> String {
    let path = raw_src.split(['?', '#']).next().unwrap_or_default();
    let decoded = image_cache::percent_decode_utf8(path);
    decoded.rsplit(['/', '\\']).next().unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_come_from_the_document_and_workspace_only_and_the_rest_is_reported() {
        let root = std::env::temp_dir().join(format!("plume-export-scope-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["work/doc", "work/pics", "private"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let png = image_cache::encode_rgba_to_png(&[255, 0, 0, 255], 1, 1).unwrap();
        for file in ["work/pics/a.png", "private/b.png"] {
            fs::write(root.join(file), &png).unwrap();
        }
        let base = root.join("work/doc");
        let roots = [root.join("work")];
        let skipped = RefCell::default();
        let scope = ExportScope { extra_roots: &roots, skipped: Some(&skipped), ..ExportScope::new(Some(&base)) };

        assert!(scope.read_image("../pics/a.png").is_some());
        assert!(scope.read_image("../../private/b.png").is_none());
        assert!(scope.read_image("missing.png").is_none());
        assert_eq!(skipped.borrow().len(), 1, "a missing file is not a refused one");
        let alone = ExportScope::new(Some(&base));
        assert!(alone.read_image("../pics/a.png").is_none(), "no workspace open");
        fs::remove_dir_all(&root).unwrap();
    }
}
