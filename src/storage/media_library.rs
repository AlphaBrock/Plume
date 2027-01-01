//! 按年/月/日分类的本地媒体库管理（图片存入 `~/Pictures/Plume/YYYY/MM/DD/`，视频存入 `~/Videos/Plume/YYYY/MM/DD/`）
//! 以及基于内容指纹的去重写入与旧缓存迁移。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{data_dir, home_dir};

/// 粘贴、拖入、插入的图片存 `~/Pictures/Plume/YYYY/MM/DD/`，视频存 `~/Videos/Plume/YYYY/MM/DD/`
/// （固定用英文名，切换界面语言不会分成两个目录）
const MEDIA_LIBRARY_NAME: &str = "Plume";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
}

impl MediaKind {
    fn folder_name(self) -> &'static str {
        match self {
            Self::Image => "images",
            Self::Video => "videos",
        }
    }

    fn default_ext(self) -> &'static str {
        match self {
            Self::Image => "png",
            Self::Video => "mp4",
        }
    }

    /// 用户家目录下放这类媒体的系统文件夹
    fn library_folder(self) -> &'static str {
        match self {
            Self::Image => "Pictures",
            Self::Video => "Videos",
        }
    }
}

/// 媒体库根目录：图片 `<家目录>/Pictures/Plume/`，视频 `<家目录>/Videos/Plume/`
pub fn media_library_root_in(home: &Path, kind: MediaKind) -> PathBuf {
    home.join(kind.library_folder()).join(MEDIA_LIBRARY_NAME)
}

/// 媒体库根目录（用于判断拖拽/选择的源文件是否已经在 Plume 媒体库里）
pub fn media_library_root(kind: MediaKind) -> Option<PathBuf> {
    Some(media_library_root_in(&home_dir()?, kind))
}

/// 按年/月/日分类的媒体写入目录：
/// 图片 `<家目录>/Pictures/Plume/YYYY/MM/DD/`，视频 `<家目录>/Videos/Plume/YYYY/MM/DD/`
pub fn media_library_dated_dir_in(
    home: &Path,
    kind: MediaKind,
    (year, month, day): (u16, u16, u16),
) -> PathBuf {
    media_library_root_in(home, kind)
        .join(format!("{year:04}"))
        .join(format!("{month:02}"))
        .join(format!("{day:02}"))
}

/// 粘贴、拖入、插入的媒体按当天年月日存这里，文档里写绝对路径：文档挪到别处、未命名文档另存后都还能显示
pub fn media_library_dated_dir(kind: MediaKind) -> Option<PathBuf> {
    Some(media_library_dated_dir_in(
        &home_dir()?,
        kind,
        crate::platform::local_ymd(),
    ))
}

/// 写进 Markdown 的绝对路径，统一用正斜杠：`C:/Users/...`
pub fn markdown_abs_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 旧版本按日期分类的临时媒体缓存目录（仅测试造旧数据用）。
#[cfg(test)]
pub fn media_cache_dir_in(base: &Path, kind: MediaKind, date_slug: &str) -> io::Result<PathBuf> {
    let dir = base.join(kind.folder_name()).join(date_slug);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn sanitize_media_stem(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' || (!ch.is_ascii() && !ch.is_whitespace()) {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.chars().count() >= 40 {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;
/// 不超过这个大小的媒体文件整份参与哈希和比对
const FULL_HASH_LIMIT: u64 = 8 * 1024 * 1024;
/// 更大的文件（视频）按长度 + 均匀分布的 17 段（头、正中、尾都在内）取指纹，避免整份读一遍卡住界面
const SAMPLE_CHUNKS: u64 = 17;
const SAMPLE_CHUNK: usize = 64 * 1024;

fn fnv64(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// 内存里的媒体（剪贴板截图等）整份算 64 位哈希
fn bytes_content_hash(bytes: &[u8]) -> u64 {
    fnv64(fnv64(FNV_OFFSET, &(bytes.len() as u64).to_le_bytes()), bytes)
}

/// 大文件抽样的各段起点：首段从 0 开始、末段贴着文件尾，中间均匀分布
fn sample_offsets(len: u64) -> impl Iterator<Item = u64> {
    let span = len.saturating_sub(SAMPLE_CHUNK as u64);
    (0..SAMPLE_CHUNKS).map(move |i| span * i / (SAMPLE_CHUNKS - 1))
}

fn read_chunk_at(f: &mut fs::File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    f.seek(SeekFrom::Start(offset))?;
    f.read_exact(buf)
}

/// 文件内容指纹：小文件整份，大文件长度 + 均匀分布的各段
fn file_content_hash(path: &Path, len: u64) -> io::Result<u64> {
    if len <= FULL_HASH_LIMIT {
        return Ok(bytes_content_hash(&fs::read(path)?));
    }
    let mut f = fs::File::open(path)?;
    let mut hash = fnv64(FNV_OFFSET, &len.to_le_bytes());
    let mut buf = vec![0u8; SAMPLE_CHUNK];
    for offset in sample_offsets(len) {
        read_chunk_at(&mut f, offset, &mut buf)?;
        hash = fnv64(hash, &buf);
    }
    Ok(hash)
}

/// 两个文件内容是否一样：先比长度，小文件逐字节比，大文件比参与指纹的那些段
fn same_file_content(a: &Path, b: &Path) -> io::Result<bool> {
    let len = fs::metadata(a)?.len();
    if fs::metadata(b)?.len() != len {
        return Ok(false);
    }
    if len <= FULL_HASH_LIMIT {
        return Ok(fs::read(a)? == fs::read(b)?);
    }
    let (mut fa, mut fb) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; SAMPLE_CHUNK], vec![0u8; SAMPLE_CHUNK]);
    for offset in sample_offsets(len) {
        read_chunk_at(&mut fa, offset, &mut ba)?;
        read_chunk_at(&mut fb, offset, &mut bb)?;
        if ba != bb {
            return Ok(false);
        }
    }
    Ok(true)
}

/// 在 `dir` 里给 `stem.ext` 找位置：不存在就用它；已有且内容相同就复用（返回 true）；
/// 已有但内容不同（哈希撞了或旧文件被改过）就依次试 `stem-1.ext`、`stem-2.ext`……
fn place_media(
    dir: &Path,
    stem: &str,
    ext: &str,
    is_same: impl Fn(&Path) -> io::Result<bool>,
) -> io::Result<(PathBuf, bool)> {
    for n in 0..100u32 {
        let base = if n == 0 { stem.to_string() } else { format!("{stem}-{n}") };
        let name = if ext.is_empty() { base } else { format!("{base}.{ext}") };
        let target = dir.join(name);
        if !target.exists() {
            return Ok((target, false));
        }
        if is_same(&target)? {
            return Ok((target, true));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many media files with the same name",
    ))
}

/// 把内存字节写进旧版本的按日期缓存目录（测试里造旧数据用）。
#[cfg(test)]
pub fn cache_media_bytes_in(
    base: &Path,
    kind: MediaKind,
    date_slug: &str,
    bytes: &[u8],
    preferred_stem: &str,
    ext: &str,
) -> io::Result<PathBuf> {
    let dir = media_cache_dir_in(base, kind, date_slug)?;
    write_media_bytes_to(&dir, kind, bytes, preferred_stem, ext)
}

/// 把媒体字节写进指定目录（图片/视频目录），文件名带内容哈希，同内容不重复写。
pub fn write_media_bytes_to(
    dir: &Path,
    kind: MediaKind,
    bytes: &[u8],
    preferred_stem: &str,
    ext: &str,
) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let clean_ext = ext
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    let final_ext = if clean_ext.is_empty() {
        kind.default_ext().to_string()
    } else {
        clean_ext
    };
    let stem = sanitize_media_stem(
        preferred_stem,
        match kind {
            MediaKind::Image => "image",
            MediaKind::Video => "video",
        },
    );
    let hash = bytes_content_hash(bytes);
    let (target, reused) = place_media(dir, &format!("{stem}-{hash:016x}"), &final_ext, |p| {
        Ok(fs::metadata(p)?.len() == bytes.len() as u64 && fs::read(p)? == bytes)
    })?;
    if !reused {
        fs::write(&target, bytes)?;
    }
    Ok(target)
}

/// 把本地媒体文件复制进指定目录（图片/视频目录），文件名带内容哈希，同内容不重复复制。
pub fn copy_media_file_to(dir: &Path, kind: MediaKind, source: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(match kind {
            MediaKind::Image => "image",
            MediaKind::Video => "video",
        });
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or(kind.default_ext())
        .to_ascii_lowercase();

    // 同一份媒体反复拖进来只存一份；文件名里的哈希只用来找候选，复用前还要核对内容
    let meta_len = fs::metadata(source)?.len();
    let hash = file_content_hash(source, meta_len)?;
    // 从图片库里复制时名字已经带着哈希，不再加一遍
    let stem = stem.strip_suffix(&format!("-{hash:016x}")).unwrap_or(stem);
    let clean_stem = sanitize_media_stem(
        stem,
        match kind {
            MediaKind::Image => "image",
            MediaKind::Video => "video",
        },
    );
    let (target, reused) = place_media(dir, &format!("{clean_stem}-{hash:016x}"), &ext, |p| {
        same_file_content(p, source)
    })?;
    if !reused {
        copy_whole(source, dir, &target)?;
    }
    Ok(target)
}

const PARTIAL_COPY_PREFIX: &str = ".plume-copy-";

/// 先复制成临时文件再改名：视频很大，复制到一半退出了，也不会留下一个名字正确、内容只有半截的文件。
fn copy_whole(source: &Path, dir: &Path, target: &Path) -> io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(1);
    remove_abandoned_copies(dir);
    let name = format!("{PARTIAL_COPY_PREFIX}{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
    let partial = dir.join(name);
    let result = fs::copy(source, &partial).and_then(|_| fs::rename(&partial, target));
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

/// 清掉以前没复制完的临时文件。一天以内的可能是另一个窗口正在复制，不动。
fn remove_abandoned_copies(dir: &Path) {
    const ABANDONED_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(PARTIAL_COPY_PREFIX);
        let age = || entry.metadata().and_then(|metadata| metadata.created()).ok()?.elapsed().ok();
        if ours && age().is_some_and(|age| age > ABANDONED_AFTER) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 未命名文档第一次保存时用：旧版本把粘贴的媒体先放在应用数据目录的缓存里，
/// 把这些文件复制到按年月日分类的图片/视频目录（见 [`media_library_dated_dir`]），改写成那里的绝对路径。没有要改的返回 `None`。
pub fn relocate_cached_media(markdown: &str) -> io::Result<Option<String>> {
    let (Some(base), Some(home)) = (data_dir(), home_dir()) else {
        return Ok(None);
    };
    relocate_cached_media_in(markdown, &base, &home, crate::platform::local_ymd())
}

pub fn relocate_cached_media_in(
    markdown: &str,
    cache_base: &Path,
    home: &Path,
    ymd: (u16, u16, u16),
) -> io::Result<Option<String>> {
    let mut out = markdown.to_string();
    let mut changed = false;
    for kind in [MediaKind::Image, MediaKind::Video] {
        let assets = media_library_dated_dir_in(home, kind, ymd);
        let root = cache_base
            .join(kind.folder_name())
            .to_string_lossy()
            .replace('\\', "/");
        let prefix = format!("{root}/");
        let mut search_from = 0;
        while let Some(found) = out[search_from..].find(&prefix) {
            let start = search_from + found;
            // 若路径包含在 `<...>`、`"` 或 `'` 内，则匹配对应闭合分隔符；
            // 否则从 `prefix` 之后（避免在含空格的 Windows 用户名目录如 `C:/Users/Jack Chen/` 内被提前截断）开始找边界。
            let prev_byte = start.checked_sub(1).and_then(|i| out.as_bytes().get(i)).copied();
            let scan_from = start + prefix.len();
            let end = match prev_byte {
                Some(b'<') => out[scan_from..]
                    .find(['>', '\n', '\r'])
                    .map_or(out.len(), |n| scan_from + n),
                Some(q @ (b'"' | b'\'')) => out[scan_from..]
                    .find([q as char, '\n', '\r'])
                    .map_or(out.len(), |n| scan_from + n),
                _ => out[scan_from..]
                    .find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | '<'))
                    .map_or(out.len(), |n| scan_from + n),
            };
            let source = PathBuf::from(&out[start..end]);
            let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                search_from = end;
                continue;
            };
            if !source.is_file() {
                search_from = end;
                continue;
            }
            fs::create_dir_all(&assets)?;
            let path = Path::new(&name);
            let stem = path
                .file_stem()
                .map_or_else(|| name.clone(), |s| s.to_string_lossy().into_owned());
            let ext = path
                .extension()
                .map_or_else(String::new, |e| e.to_string_lossy().into_owned());
            let (target, reused) =
                place_media(&assets, &stem, &ext, |p| same_file_content(p, &source))?;
            if !reused {
                fs::copy(&source, &target)?;
            }
            let abs = markdown_abs_path(&target);
            let bare_link = out[..start].ends_with('(');
            let replacement = if bare_link && abs.contains(' ') {
                format!("<{abs}>")
            } else {
                abs
            };
            out.replace_range(start..end, &replacement);
            search_from = start + replacement.len();
            changed = true;
        }
    }
    Ok(changed.then_some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("plume-media-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cached_media_moves_into_pictures_and_videos_on_first_save() {
        let cache = temp_dir("relocate-cache");
        let home = temp_dir("relocate-home");
        let ymd = (2026, 12, 4);
        let img =
            cache_media_bytes_in(&cache, MediaKind::Image, "2026-12-02", b"png", "paste", "png")
                .unwrap();
        let vid =
            cache_media_bytes_in(&cache, MediaKind::Video, "2026-12-02", b"mp4", "clip", "mp4")
                .unwrap();
        let (img_s, vid_s) = (markdown_abs_path(&img), markdown_abs_path(&vid));
        let md = format!(
            "前文\n\n![image]({img_s})\n\n<video src=\"{vid_s}\"></video>\n[外链](https://e.com/a.png)\n"
        );
        let moved = relocate_cached_media_in(&md, &cache, &home, ymd)
            .unwrap()
            .unwrap();
        let pic = home
            .join("Pictures")
            .join("Plume")
            .join("2026")
            .join("12")
            .join("04")
            .join(img.file_name().unwrap());
        let mov = home
            .join("Videos")
            .join("Plume")
            .join("2026")
            .join("12")
            .join("04")
            .join(vid.file_name().unwrap());
        assert_eq!(
            moved,
            format!(
                "前文\n\n![image]({})\n\n<video src=\"{}\"></video>\n[外链](https://e.com/a.png)\n",
                markdown_abs_path(&pic),
                markdown_abs_path(&mov)
            )
        );
        assert!(pic.is_file() && mov.is_file());
        assert!(
            relocate_cached_media_in("![a](assets/x.png)\n", &cache, &home, ymd)
                .unwrap()
                .is_none()
        );
        fs::remove_dir_all(&cache).unwrap();
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn media_library_deduplicates_and_sanitizes() {
        let home = temp_dir("media-library");
        let ymd = (2026, 4, 9);
        let pics_root = media_library_root_in(&home, MediaKind::Image);
        let vids_root = media_library_root_in(&home, MediaKind::Video);
        assert!(pics_root.ends_with(Path::new("Pictures").join("Plume")));
        assert!(vids_root.ends_with(Path::new("Videos").join("Plume")));

        let pics = media_library_dated_dir_in(&home, MediaKind::Image, ymd);
        let vids = media_library_dated_dir_in(&home, MediaKind::Video, ymd);
        assert!(
            pics.ends_with(
                Path::new("Pictures")
                    .join("Plume")
                    .join("2026")
                    .join("04")
                    .join("09")
            )
        );
        assert!(
            vids.ends_with(
                Path::new("Videos")
                    .join("Plume")
                    .join("2026")
                    .join("04")
                    .join("09")
            )
        );
        let p1 =
            write_media_bytes_to(&pics, MediaKind::Image, b"fake-png-bytes", "My Shot 01", "PNG")
                .unwrap();
        let p2 =
            write_media_bytes_to(&pics, MediaKind::Image, b"fake-png-bytes", "My Shot 01", "png")
                .unwrap();
        assert_eq!(p1, p2);
        assert!(p1.starts_with(&pics) && p1.starts_with(&pics_root) && p1.exists());
        assert!(!p1.file_name().unwrap().to_string_lossy().contains(' '));

        let src_vid = home.join("demo clip.mp4");
        fs::write(&src_vid, b"fake-mp4-video-data").unwrap();
        let v1 = copy_media_file_to(&vids, MediaKind::Video, &src_vid).unwrap();
        let v2 = copy_media_file_to(&vids, MediaKind::Video, &src_vid).unwrap();
        assert_eq!(v1, v2);
        assert!(v1.starts_with(&vids) && v1.starts_with(&vids_root) && v1.exists());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn media_dedup_checks_content_before_reusing() {
        let dir = temp_dir("media-dedup");
        let out = dir.join("assets");

        let len = (FULL_HASH_LIMIT + 3 * 1024 * 1024) as usize;
        let a_bytes = vec![7u8; len];
        let mut b_bytes = a_bytes.clone();
        b_bytes[len / 2] = 9;
        let a = dir.join("a.mp4");
        let b = dir.join("b.mp4");
        fs::write(&a, &a_bytes).unwrap();
        fs::write(&b, &b_bytes).unwrap();
        let a1 = copy_media_file_to(&out, MediaKind::Video, &a).unwrap();
        let a2 = copy_media_file_to(&out, MediaKind::Video, &a).unwrap();
        assert_eq!(a1, a2, "same file is stored once");
        let b1 = copy_media_file_to(&out, MediaKind::Video, &b).unwrap();
        assert_ne!(a1, b1);
        assert_eq!(fs::read(&b1).unwrap(), b_bytes);

        assert!(
            fs::read_dir(&out).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().starts_with(PARTIAL_COPY_PREFIX)),
            "no partial copy is left behind"
        );

        let small = dir.join("shot.png");
        fs::write(&small, b"real-image").unwrap();
        let s1 = copy_media_file_to(&out, MediaKind::Image, &small).unwrap();
        fs::write(&s1, b"something else").unwrap();
        let s2 = copy_media_file_to(&out, MediaKind::Image, &small).unwrap();
        assert_ne!(s1, s2);
        assert!(s2.to_string_lossy().ends_with("-1.png"), "{}", s2.display());
        assert_eq!(fs::read(&s1).unwrap(), b"something else");
        assert_eq!(fs::read(&s2).unwrap(), b"real-image");

        let m1 = write_media_bytes_to(&out, MediaKind::Image, b"pasted", "paste", "png").unwrap();
        fs::write(&m1, b"tampered").unwrap();
        let m2 = write_media_bytes_to(&out, MediaKind::Image, b"pasted", "paste", "png").unwrap();
        assert_ne!(m1, m2);
        assert_eq!(fs::read(&m2).unwrap(), b"pasted");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn relocating_cached_media_does_not_overwrite_other_assets() {
        let dir = temp_dir("media-relocate-clash");
        let cache = dir.join("cache");
        let home = dir.join("home");
        let ymd = (2026, 12, 4);
        let pics = media_library_dated_dir_in(&home, MediaKind::Image, ymd);
        let cached =
            cache_media_bytes_in(&cache, MediaKind::Image, "2026-12-02", b"new", "pic", "png")
                .unwrap();
        let name = cached.file_name().unwrap().to_string_lossy().into_owned();
        fs::create_dir_all(&pics).unwrap();
        fs::write(pics.join(&name), b"other doc's image").unwrap();

        let md = format!("![](<{}>)", markdown_abs_path(&cached));
        let out = relocate_cached_media_in(&md, &cache, &home, ymd)
            .unwrap()
            .unwrap();
        let stem = name.trim_end_matches(".png");
        let renamed = pics.join(format!("{stem}-1.png"));
        assert_eq!(out, format!("![](<{}>)", markdown_abs_path(&renamed)));
        assert_eq!(fs::read(pics.join(&name)).unwrap(), b"other doc's image");
        assert_eq!(fs::read(&renamed).unwrap(), b"new");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn relocating_cached_media_supports_spaces_in_cache_path() {
        let dir = temp_dir("media relocate space");
        let cache = dir.join("cache dir");
        let home = dir.join("home dir");
        let ymd = (2026, 12, 6);
        let cached =
            cache_media_bytes_in(&cache, MediaKind::Image, "2026-12-06", b"img-bytes", "shot", "png")
                .unwrap();
        let md = format!("![alt](<{}>)\n<img src=\"{}\">", markdown_abs_path(&cached), markdown_abs_path(&cached));
        let out = relocate_cached_media_in(&md, &cache, &home, ymd)
            .unwrap()
            .expect("should relocate both angle-bracket and quoted paths with spaces");
        let target = media_library_dated_dir_in(&home, MediaKind::Image, ymd)
            .join(cached.file_name().unwrap());
        let expected_abs = markdown_abs_path(&target);
        assert_eq!(out, format!("![alt](<{expected_abs}>)\n<img src=\"{expected_abs}\">"));
        assert!(target.is_file());
        fs::remove_dir_all(&dir).unwrap();
    }
}
