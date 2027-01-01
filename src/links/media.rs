//! 笔记里的图片、视频、音频有没有放在工作区里，以及怎么把外面的放进来。
//!
//! 同步只传工作区里的文件，而截图默认存在系统的“图片”文件夹，笔记里写的是这台电脑上的绝对路径，
//! 换一台电脑就打不开。这里找出这样的引用，把文件复制到笔记旁边，再把地址改成相对路径；原文件不动。

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use markdown::mdast::Node;
use regex::Regex;

use super::{Base, Link, encode_path, extract, relative_path, resolve_path, split_local};
use crate::markdown::blocks::for_each_parsed_chunk;
use crate::markdown::html_ast::{ImageSrc, media_srcs};
use crate::markdown::richtext::{is_image_extension, is_video_extension};
use crate::media::video_player::is_audio_extension_uri;
use crate::storage::sidebar::path_within;

/// 一处换了电脑就打不开的引用
struct Stray {
    /// 地址在原文里的范围
    range: Range<usize>,
    spot: Spot,
    /// 指向的文件
    file: PathBuf,
    /// 地址后面的 `?…#…`
    tail: String,
}

/// 地址写在哪里，决定换的时候怎么转义
enum Spot {
    Markdown { angle: bool },
    Html(ImageSrc),
}

/// 找到的引用一共涉及多少
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Strays {
    /// 有这种引用的笔记
    pub documents: Vec<PathBuf>,
    /// 不在工作区里的文件有几个
    pub files: usize,
    /// 它们一共多大
    pub bytes: u64,
    /// 文件在工作区里，只是写成了绝对路径的有几处
    pub absolute: usize,
}

impl Strays {
    pub fn is_empty(&self) -> bool {
        self.documents.is_empty()
    }
}

/// 把外面的文件放进来的结果
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gathered {
    /// 改了几篇笔记
    pub documents: usize,
    /// 放进来几个文件
    pub files: usize,
    /// 没能放进来或者没能改的，以及原因
    pub failed: Vec<(PathBuf, String)>,
}

fn is_media(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    is_image_extension(ext) || is_video_extension(ext) || is_audio_extension_uri(&path.to_string_lossy())
}

/// 值不值得解析：指到外面去的地址里总有 `..` 或盘符。大多数笔记在这里就排除了
fn worth_parsing(text: &str) -> bool {
    static OUTWARD: LazyLock<Regex> = LazyLock::new(|| {
        let root = if cfg!(windows) { "" } else { r#"|[(<"'= ]/"# };
        Regex::new(&format!(r"(?i)\.\.[/\\]|(?:^|[^a-z])[a-z]:[/\\]{root}")).expect("outward address pattern")
    });
    OUTWARD.is_match(text)
}

fn strays(text: &str, doc: &Path, root: &Path) -> Vec<Stray> {
    let mut found = Vec::new();
    if !worth_parsing(text) {
        return found;
    }
    let mut add = |range: Range<usize>, url: &str, spot: Spot| {
        let Some((path, tail)) = split_local(url) else { return };
        let Some((file, base)) = resolve_path(path, doc, Some(root), &|p| is_media(p) && p.is_file()) else { return };
        if !path_within(&file, root) || base == Base::Absolute {
            found.push(Stray { range, spot, file, tail: tail.to_string() });
        }
    };
    for link in extract(text) {
        if let Link::Url { dest, url, angle } = link {
            add(dest, &url, Spot::Markdown { angle });
        }
    }
    if text.contains('<') {
        for_each_parsed_chunk(text, |chunk, at, tree| html_strays(tree, chunk, at, &mut add));
    }
    found.sort_by_key(|s| s.range.start);
    found
}

fn html_strays(node: &Node, src: &str, at: usize, add: &mut impl FnMut(Range<usize>, &str, Spot)) {
    if let (Node::Html(_), Some(p)) = (node, node.position()) {
        let start = at + p.start.offset;
        for s in media_srcs(&src[p.start.offset..p.end.offset]) {
            let url = s.url.clone();
            add(start + s.range.start..start + s.range.end, &url, Spot::Html(s));
        }
    }
    for child in node.children().map_or(&[][..], Vec::as_slice) {
        html_strays(child, src, at, add);
    }
}

/// 在这些笔记里找。`read` 返回不带 BOM 的正文，读不了的返回 `None`
pub fn find(documents: &[PathBuf], root: &Path, read: &dyn Fn(&Path) -> Option<String>, cancelled: &dyn Fn() -> bool) -> Strays {
    let mut out = Strays::default();
    let mut seen = HashSet::new();
    for doc in documents {
        if cancelled() {
            break;
        }
        let Some(text) = read(doc) else { continue };
        let here = strays(&text, doc, root);
        if here.is_empty() {
            continue;
        }
        out.documents.push(doc.clone());
        for stray in here {
            if path_within(&stray.file, root) {
                out.absolute += 1;
            } else if seen.insert(stray.file.clone()) {
                out.files += 1;
                out.bytes += stray.file.metadata().map_or(0, |m| m.len());
            }
        }
    }
    out
}

/// 一次整理：同一个文件在几篇笔记里出错只报一次
pub struct Gather<'a> {
    root: &'a Path,
    /// 笔记旁边哪个文件夹放图片
    dir_for: &'a dyn Fn(&Path) -> PathBuf,
    /// 把文件复制进文件夹，返回新文件；内容相同的已经在那里就直接用它
    copy: &'a dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    placed: HashMap<(PathBuf, PathBuf), PathBuf>,
    refused: HashSet<PathBuf>,
    pub result: Gathered,
}

impl<'a> Gather<'a> {
    pub fn new(root: &'a Path, dir_for: &'a dyn Fn(&Path) -> PathBuf, copy: &'a dyn Fn(&Path, &Path) -> Result<PathBuf, String>) -> Self {
        Self { root, dir_for, copy, placed: HashMap::new(), refused: HashSet::new(), result: Gathered::default() }
    }

    /// 复制 `doc` 用到的外面的文件，返回改好地址的正文和改了几处。没改到的字节不动
    pub fn rewrite(&mut self, text: &str, doc: &Path) -> (String, usize) {
        let dir = (self.dir_for)(doc);
        let mut edits = Vec::new();
        for stray in strays(text, doc, self.root) {
            let Some(file) = self.place(&stray.file, &dir) else { continue };
            let Some(path) = doc.parent().and_then(|from| relative_path(from, &file)) else { continue };
            let new = match &stray.spot {
                Spot::Markdown { angle } => encode_path(&path, false, *angle) + &stray.tail,
                Spot::Html(src) => src.written(&(encode_path(&path, false, true) + &stray.tail)),
            };
            edits.push((stray.range, new));
        }
        (crate::search::apply_edits(text, &edits), edits.len())
    }

    /// 文件该放在哪里；已经在工作区里的不用动
    fn place(&mut self, file: &Path, dir: &Path) -> Option<PathBuf> {
        if path_within(file, self.root) {
            return Some(file.to_path_buf());
        }
        let key = (file.to_path_buf(), dir.to_path_buf());
        if let Some(done) = self.placed.get(&key) {
            return Some(done.clone());
        }
        if self.refused.contains(file) {
            return None;
        }
        match (self.copy)(file, dir) {
            Ok(new) => {
                self.result.files += 1;
                self.placed.insert(key, new.clone());
                Some(new)
            }
            Err(why) => {
                self.refused.insert(file.to_path_buf());
                self.result.failed.push((file.to_path_buf(), why));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    struct Dirs(PathBuf);

    impl Drop for Dirs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn slashes(p: &Path) -> String {
        p.to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn files_outside_move_next_to_the_note() {
        let base = Dirs(std::env::temp_dir().join(format!("plume-strays-{}", std::process::id())));
        let (root, library) = (base.0.join("notes"), base.0.join("My Pictures"));
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(root.join("img")).unwrap();
        fs::create_dir_all(&library).unwrap();
        for name in ["截图 1.png", "b.png", "v.mp4", "rec.wav", "secret.txt"] {
            fs::write(library.join(name), name).unwrap();
        }
        fs::write(root.join("img/in.png"), "in").unwrap();
        let (lib, inside) = (slashes(&library), slashes(&root));
        let doc = root.join("sub/a.md");
        let text = format!(
            "# 标题\r\n\r\n![图](<{lib}/截图 1.png> \"说明\") ![再来](<{lib}/截图 1.png>)\r\n\r\n![b](../../My%20Pictures/b.png#x)\r\n\r\n\
             <video src=\"{lib}/v.mp4\" controls></video>\r\n\r\n文字 <img src='{lib}/b.png' width=20> 和 [录音]({}/rec.wav)\r\n\r\n\
             ![在里面]({inside}/img/in.png) ![相对](../img/in.png) ![网上](https://x.com/a.png) ![没有](<{lib}/none.png>)\r\n\r\n\
             [别的](<{lib}/secret.txt>)\r\n\r\n```\r\n![代码](<{lib}/b.png>)\r\n```\r\n",
            lib.replace(' ', "%20"),
        );
        fs::write(&doc, &text).unwrap();
        let read = |p: &Path| fs::read_to_string(p).ok();
        let found = find(std::slice::from_ref(&doc), &root, &read, &|| false);
        assert_eq!((found.documents.len(), found.files, found.absolute), (1, 4, 1));
        assert!(found.bytes > 0);

        let dir_for = |doc: &Path| doc.parent().unwrap().join("assets");
        let copy = |from: &Path, dir: &Path| {
            fs::create_dir_all(dir).unwrap();
            let to = dir.join(from.file_name().unwrap());
            fs::copy(from, &to).map(|_| to).map_err(|e| e.to_string())
        };
        let mut gather = Gather::new(&root, &dir_for, &copy);
        let (new, count) = gather.rewrite(&text, &doc);
        assert_eq!((count, gather.result.files, gather.result.failed.len()), (7, 4, 0));
        let expected = text
            .replacen(&format!("<{lib}/截图 1.png>"), "<assets/截图 1.png>", 2)
            .replacen("../../My%20Pictures/b.png#x", "assets/b.png#x", 1)
            .replacen(&format!("{lib}/v.mp4"), "assets/v.mp4", 1)
            .replacen(&format!("'{lib}/b.png'"), "'assets/b.png'", 1)
            .replacen(&format!("{}/rec.wav", lib.replace(' ', "%20")), "assets/rec.wav", 1)
            .replacen(&format!("{inside}/img/in.png"), "../img/in.png", 1);
        assert_eq!(new, expected);
        // 整理过就不再提醒，原文件还在
        fs::write(&doc, &new).unwrap();
        assert!(find(std::slice::from_ref(&doc), &root, &read, &|| false).is_empty());
        assert!(library.join("b.png").exists());
    }

    #[test]
    fn ordinary_notes_are_not_parsed() {
        for plain in ["# 标题\n\n![a](assets/a.png) [b](https://x.com/a.png)", "时间 10:30，见 http://a.b/c"] {
            assert!(!worth_parsing(plain), "{plain}");
        }
        for outward in ["![a](C:/x/a.png)", "<img src='d:\\x.png'>", "![a](..\\x.png)", "![a](<../../a b.png>)"] {
            assert!(worth_parsing(outward), "{outward}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_copied_keeps_its_address() {
        let base = Dirs(std::env::temp_dir().join(format!("plume-strays-fail-{}", std::process::id())));
        let root = base.0.join("notes");
        fs::create_dir_all(&root).unwrap();
        fs::write(base.0.join("a.png"), "a").unwrap();
        let text = "![a](../a.png) ![a](../a.png)\n";
        let mut gather = Gather::new(&root, &|doc| doc.parent().unwrap().join("assets"), &|_, _| Err("full".into()));
        assert_eq!(gather.rewrite(text, &root.join("n.md")), (text.to_string(), 0));
        assert_eq!(gather.result.failed.len(), 1);
    }
}
