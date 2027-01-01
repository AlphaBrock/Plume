//! 认出冲突副本：两台电脑改了同一个文件时，同步软件会把其中一份改名存在旁边。
//!
//! 只认有固定写法的名字，而且原来的文件要还在旁边，才算冲突副本；
//! OneDrive 只在名字后面加电脑名（`笔记-DESKTOP.md`），和用户自己起的名字分不开，不认。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopySource {
    /// Plume 自己的同步留下的
    Plume,
    Syncthing,
    Dropbox,
    /// Nextcloud、ownCloud 客户端
    Nextcloud,
}

impl CopySource {
    pub fn name(self) -> &'static str {
        match self {
            Self::Plume => "Plume",
            Self::Syncthing => "Syncthing",
            Self::Dropbox => "Dropbox",
            Self::Nextcloud => "Nextcloud",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictCopy {
    pub original: PathBuf,
    pub copy: PathBuf,
    pub source: CopySource,
}

static PATTERNS: LazyLock<[(CopySource, Regex); 4]> = LazyLock::new(|| {
    let re = |p: &str| Regex::new(p).expect("conflict name pattern");
    [
        (CopySource::Plume, re(r"^(.+) \(conflict copy \d{4}-\d{2}-\d{2} \d{6}(?: \d+)?\)$")),
        (CopySource::Syncthing, re(r"^(.+)\.sync-conflict-\d{8}-\d{6}(?:-[A-Z0-9]{7})?$")),
        // `笔记 (conflicted copy 2018-04-10 093612)`；新版客户端前面带用户名
        (CopySource::Nextcloud, re(r"^(.+) \((?:conflicted copy|[^()]+ conflicted copy) \d{4}-\d{2}-\d{2} \d{6}\)$")),
        // `笔记 (小明's conflicted copy 2026-04-15)`，同一天再有就带序号；中文版是“冲突的副本”
        (
            CopySource::Dropbox,
            re(r"^(.+) \([^()]*(?:conflicted copy|冲突的?副本|衝突複本)[^()]*\d{4}-\d{2}-\d{2}(?: \(\d+\))?\)(?: \(\d+\))?$"),
        ),
    ]
});

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

/// 冲突副本的文件名 → 原来的文件名和来源；不是冲突副本返回 `None`
pub fn parse_copy_name(name: &str) -> Option<(String, CopySource)> {
    // 每个文件名都要过一遍，先用便宜的判断筛掉绝大多数
    let (stem, ext) = split_ext(name);
    if !stem.ends_with(')') && !stem.contains(".sync-conflict-") {
        return None;
    }
    PATTERNS.iter().find_map(|(source, re)| {
        let base = re.captures(stem)?.get(1)?.as_str();
        Some((format!("{base}{ext}"), *source))
    })
}

/// 在一批文件里找冲突副本，按原文件排好。原文件不在其中的不算：那份副本现在就是唯一的一份，
/// 当成普通文件更稳妥
pub fn find_copies<'a>(files: impl IntoIterator<Item = &'a Path>) -> Vec<ConflictCopy> {
    let key = |p: &Path| p.to_string_lossy().replace('\\', "/").to_lowercase();
    let mut by_path: HashMap<String, &Path> = HashMap::new();
    let mut copies = Vec::new();
    for path in files {
        by_path.insert(key(path), path);
        let Some((name, source)) = path.file_name().and_then(|n| n.to_str()).and_then(parse_copy_name) else {
            continue;
        };
        copies.push((path, name, source));
    }
    let mut found: Vec<ConflictCopy> = copies
        .into_iter()
        .filter_map(|(copy, name, source)| {
            // 副本又起了冲突时会叠两层后缀，一直剥到存在的那个文件
            let mut name = name;
            loop {
                if let Some(original) = by_path.get(&key(&copy.with_file_name(&name))) {
                    return Some(ConflictCopy { original: original.to_path_buf(), copy: copy.to_path_buf(), source });
                }
                name = parse_copy_name(&name)?.0;
            }
        })
        .collect();
    found.sort_by(|a, b| (&a.original, &a.copy).cmp(&(&b.original, &b.copy)));
    found
}

/// Plume 自己写冲突副本时用的文件名，`stamp` 形如 `2026-01-01 093012`。`taken` 判断名字是不是已经被占了
pub fn copy_path(original: &Path, stamp: &str, taken: &dyn Fn(&Path) -> bool) -> PathBuf {
    let name = original.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = split_ext(&name);
    let mut path = original.with_file_name(format!("{stem} (conflict copy {stamp}){ext}"));
    let mut n = 2;
    while taken(&path) {
        path = original.with_file_name(format!("{stem} (conflict copy {stamp} {n}){ext}"));
        n += 1;
    }
    path
}

/// Plume 自己留下、原文件还在的冲突副本：只在本机等用户处理，不提交也不上传。
/// 原文件已经没有了的话，这份就是唯一的内容，当普通文件同步
pub fn is_pending_own_copy(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(parse_copy_name)
        .is_some_and(|(original, source)| source == CopySource::Plume && path.with_file_name(original).exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_used_by_each_tool() {
        use CopySource::*;
        for (name, original, source) in [
            ("笔记 (conflict copy 2026-01-01 093012).md", "笔记.md", Plume),
            ("笔记 (conflict copy 2026-01-01 093012 2).md", "笔记.md", Plume),
            ("a.sync-conflict-20260101-093012-ABCDEF7.md", "a.md", Syncthing),
            ("a.b.sync-conflict-20180410-093612.md", "a.b.md", Syncthing),
            ("note (conflicted copy 2018-04-10 093612).md", "note.md", Nextcloud),
            ("note (admin conflicted copy 2018-04-10 093612).md", "note.md", Nextcloud),
            ("plan (Ann's conflicted copy 2026-04-15).md", "plan.md", Dropbox),
            ("plan (Ann's conflicted copy 2026-04-15) (1).md", "plan.md", Dropbox),
            ("计划 (小明 的冲突副本 2026-04-15).md", "计划.md", Dropbox),
        ] {
            assert_eq!(parse_copy_name(name), Some((original.to_string(), source)), "{name}");
        }
    }

    #[test]
    fn ordinary_names_are_left_alone() {
        for name in [
            "note.md",
            "note (1).md",
            "note - 副本.md",
            "note-DESKTOP-1234.md",
            "how to resolve a conflicted copy.md",
            "meeting (2026-04-15).md",
            ".sync-conflict-20260101-093012-ABCDEF7.md",
            ").md",
        ] {
            assert_eq!(parse_copy_name(name), None, "{name}");
        }
    }

    #[test]
    fn a_copy_needs_its_original() {
        let files: Vec<PathBuf> = [
            "ws/b/Note.md",
            "ws/b/note.sync-conflict-20260101-093012-ABCDEF7.md",
            "ws/lonely (conflicted copy 2018-04-10 093612).md",
            "ws/a.md",
            "ws/a (Ann's conflicted copy 2026-04-15).md",
            "ws/a (Ann's conflicted copy 2026-04-15) (conflict copy 2026-05-01 101010).md",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        let found = find_copies(files.iter().map(PathBuf::as_path));
        let pairs: Vec<(&str, &str)> =
            found.iter().map(|c| (c.original.to_str().unwrap(), c.copy.to_str().unwrap())).collect();
        assert_eq!(
            pairs,
            [
                ("ws/a (Ann's conflicted copy 2026-04-15).md", "ws/a (Ann's conflicted copy 2026-04-15) (conflict copy 2026-05-01 101010).md"),
                ("ws/a.md", "ws/a (Ann's conflicted copy 2026-04-15).md"),
                ("ws/b/Note.md", "ws/b/note.sync-conflict-20260101-093012-ABCDEF7.md"),
            ]
        );
    }

    #[test]
    fn own_copies_round_trip_and_never_overwrite() {
        let original = Path::new("ws/笔记.v2.md");
        let first = copy_path(original, "2026-01-01 093012", &|_| false);
        assert_eq!(first, Path::new("ws/笔记.v2 (conflict copy 2026-01-01 093012).md"));
        let second = copy_path(original, "2026-01-01 093012", &|p| p == first);
        assert_eq!(second, Path::new("ws/笔记.v2 (conflict copy 2026-01-01 093012 2).md"));
        for p in [&first, &second] {
            let name = p.file_name().unwrap().to_str().unwrap();
            assert_eq!(parse_copy_name(name).unwrap().0, "笔记.v2.md");
        }
        assert_eq!(copy_path(Path::new("LICENSE"), "2026-01-01 093012", &|_| false), Path::new("LICENSE (conflict copy 2026-01-01 093012)"));
    }

    #[test]
    fn own_copies_wait_only_while_the_original_exists() {
        let dir = crate::sync::test_util::temp_dir("own-copy");
        let copy = dir.join("a (conflict copy 2026-01-01 093012).md");
        std::fs::write(&copy, "x").unwrap();
        assert!(!is_pending_own_copy(&copy));
        std::fs::write(dir.join("a.md"), "y").unwrap();
        assert!(is_pending_own_copy(&copy));
        assert!(!is_pending_own_copy(&dir.join("a.sync-conflict-20260101-093012-ABCDEF7.md")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
