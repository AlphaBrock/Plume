//! 文档之间的链接：`[[双链]]` 和普通 Markdown 相对链接指向哪个文件、谁链接到了当前文档、
//! 文件改名或移动之后哪些链接要改。
//!
//! 不依赖 GPUI，也不建索引：反向链接在大纲页显示着时后台扫一遍工作区，之后只重读变过的文件；
//! 改写链接只动目标那几个字节，文件的编码、BOM、换行符和其余内容原样保留。
//!
//! 双链只写文件名时可能有几个同名文件，按这个顺序取：和写链接的文档同一个文件夹的 →
//! 离工作区根目录最近的 → 路径按字母排在前面的。

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use markdown::mdast::Node;
use regex::{Regex, RegexBuilder};

use crate::markdown::blocks::for_each_parsed_chunk;
use crate::markdown::wikilink::{self, WikiLink};
use crate::search::{self, FileMatches, FileStamp, LineMatch, OpenDocText};
use crate::storage::sidebar::{path_within, remap_moved_path, same_path};

/// 双链不写扩展名时依次补上的扩展名
const EXTENSIONS: [&str; 4] = ["md", "markdown", "mdown", "mkd"];

/// 文档里的一处链接
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Wiki(WikiLink),
    /// 普通链接、图片、引用定义的地址：地址在原文里的范围（不含尖括号）、解码转义后的地址、是否写在 `<…>` 里
    Url { dest: Range<usize>, url: String, angle: bool },
}

impl Link {
    fn start(&self) -> usize {
        match self {
            Self::Wiki(w) => w.src.start,
            Self::Url { dest, .. } => dest.start,
        }
    }
}

/// 找出一篇文档里的全部链接，按出现顺序。`text` 不含 BOM，换行符不限
pub fn extract(text: &str) -> Vec<Link> {
    let mut out = Vec::new();
    if !text.contains("[[") && !text.contains("](") && !text.contains("]:") {
        return out;
    }
    for_each_parsed_chunk(text, |chunk, at, root| {
        let kids = root.children().map_or(&[][..], Vec::as_slice);
        let (wikis, _) = wikilink::confirm(kids, wikilink::candidates(chunk));
        let shift = |r: Range<usize>| r.start + at..r.end + at;
        out.extend(wikis.into_iter().map(|w| {
            Link::Wiki(WikiLink {
                src: shift(w.src),
                target: shift(w.target),
                heading: w.heading.map(shift),
                label: w.label.map(shift),
            })
        }));
        collect_urls(kids, chunk, at, &mut out);
    });
    out.sort_by_key(Link::start);
    out
}

fn collect_urls(kids: &[Node], src: &str, at: usize, out: &mut Vec<Link>) {
    for n in kids {
        let Some(r) = n.position().map(|p| p.start.offset..p.end.offset) else {
            continue;
        };
        // 方括号后面的位置，和语法树给出的地址；从那里往后找地址原文
        let found = match n {
            Node::Link(l) => {
                let after = l.children.last().and_then(Node::position).map_or(r.start + 1, |p| p.end.offset);
                src[after..r.end].find("](").map(|i| (after + i + 2, &l.url))
            }
            Node::Image(i) => closing_bracket(src, r.start + 1).map(|c| (c + 2, &i.url)),
            Node::Definition(d) => closing_bracket(src, r.start).map(|c| (c + 2, &d.url)),
            _ => None,
        };
        if let Some((from, url)) = found
            && let Some((dest, angle)) = dest_range(src, from, r.end)
            // 和语法树对不上就不碰它（自动识别的网址、带实体的地址等）
            && unescape(&src[dest.clone()]) == *url
        {
            out.push(Link::Url { dest: dest.start + at..dest.end + at, url: url.clone(), angle });
        }
        if let Some(children) = n.children() {
            collect_urls(children, src, at, out);
        }
    }
}

/// `open` 处的 `[` 对应的 `]`，后面紧跟 `(` 或 `:` 才算
fn closing_bracket(src: &str, open: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'[' => depth += 1,
            b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return matches!(bytes.get(i + 1), Some(b'(' | b':')).then_some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// 从 `from` 起跳过空白，取出地址原文的范围；第二个值表示写在 `<…>` 里
fn dest_range(src: &str, from: usize, end: usize) -> Option<(Range<usize>, bool)> {
    let body = src.get(from..end)?;
    let start = from + (body.len() - body.trim_start().len());
    let rest = &src[start..end];
    if let Some(inner) = rest.strip_prefix('<') {
        let len = inner.bytes().enumerate().position(|(i, b)| b == b'>' && !inner[..i].ends_with('\\'))?;
        return Some((start + 1..start + 1 + len, true));
    }
    let (mut depth, mut skip) = (0usize, false);
    let mut len = rest.len();
    for (i, c) in rest.char_indices() {
        if std::mem::take(&mut skip) {
            continue;
        }
        match c {
            '\\' => skip = true,
            '(' => depth += 1,
            ')' if depth == 0 => {
                len = i;
                break;
            }
            ')' => depth -= 1,
            c if c.is_ascii_whitespace() => {
                len = i;
                break;
            }
            _ => {}
        }
    }
    (len > 0).then_some((start..start + len, false))
}

/// 去掉反斜杠转义
fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && let Some(next) = chars.next_if(char::is_ascii_punctuation) {
            out.push(next);
        } else {
            out.push(c);
        }
    }
    out
}

/// 工作区里的文件，按文件名查。改名前后各建一份，就能算出同一个链接前后指向哪
pub struct Files {
    root: Option<PathBuf>,
    paths: Vec<PathBuf>,
    /// 小写文件名（含扩展名和不含扩展名各一条）→ `paths` 下标，按优先顺序
    by_name: HashMap<String, Vec<usize>>,
}

impl Files {
    pub fn new(root: Option<&Path>, mut paths: Vec<PathBuf>) -> Self {
        paths.sort_by_cached_key(|p| (p.components().count(), p.to_string_lossy().to_lowercase()));
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (ix, p) in paths.iter().enumerate() {
            let name = lower_name(p.file_name());
            let stem = lower_name(p.file_stem());
            if stem != name && has_note_extension(p) {
                by_name.entry(stem).or_default().push(ix);
            }
            by_name.entry(name).or_default().push(ix);
        }
        Self { root: root.map(Path::to_path_buf), paths, by_name }
    }

    /// 扫描工作区建立
    pub fn scan(root: Option<&Path>, cancelled: &dyn Fn() -> bool) -> Self {
        Self::new(root, root.map(|r| search::collect_markdown_files(r, cancelled)).unwrap_or_default())
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// 双链的文件部分指向哪个文件；`from` 是写链接的文档。空目标就是文档自己
    pub fn resolve_wiki(&self, target: &str, from: &Path) -> Option<&Path> {
        let target = target.trim().trim_start_matches("./").trim_start_matches(".\\");
        if target.is_empty() {
            return self.paths.iter().find(|p| same_path(p, from)).map(PathBuf::as_path);
        }
        let dir = from.parent().unwrap_or(Path::new(""));
        let wanted = Path::new(target);
        let hits: Vec<&PathBuf> =
            self.by_name.get(&lower_name(wanted.file_name())).into_iter().flatten().map(|&ix| &self.paths[ix]).collect();
        if !target.contains(['/', '\\']) {
            return hits
                .iter()
                .find(|p| p.parent().is_some_and(|d| same_path(d, dir)))
                .or(hits.first())
                .map(|p| p.as_path());
        }
        // 带文件夹的：先从文档所在文件夹算，再从工作区根目录算，最后找路径结尾一样的
        let matches = |base: &Path, p: &Path| {
            let full = normalize(&base.join(wanted));
            same_path(p, &full) || (has_note_extension(p) && same_path(&p.with_extension(""), &full))
        };
        let tail: Vec<String> = parts(wanted);
        hits.iter()
            .find(|p| matches(dir, p))
            .or_else(|| hits.iter().find(|p| self.root.as_deref().is_some_and(|r| matches(r, p))))
            .or_else(|| {
                hits.iter().find(|p| {
                    let with_ext = parts(p);
                    let without = parts(&p.with_extension(""));
                    with_ext.ends_with(&tail) || (has_note_extension(p) && without.ends_with(&tail))
                })
            })
            .map(|p| p.as_path())
    }

    /// 在 `from` 里用双链指向 `to` 时最短的写法（不含扩展名）；名字里有 `#`、方括号等写不成双链的返回 `None`
    pub fn wiki_name(&self, to: &Path, from: &Path) -> Option<String> {
        self.wiki_target(to, from, false, !has_note_extension(to))
    }

    fn wiki_target(&self, to: &Path, from: &Path, with_dir: bool, with_ext: bool) -> Option<String> {
        let name = if with_ext { to.file_name() } else { to.file_stem() }?.to_str()?;
        let resolves = |t: &str| self.resolve_wiki(t, from).is_some_and(|p| same_path(p, to));
        if !with_dir && wikilink::can_name(name) && resolves(name) {
            return Some(name.to_string());
        }
        let root = self.root.as_deref().filter(|r| path_within(to, r))?;
        let rel: PathBuf = to.components().skip(root.components().count()).collect();
        let rel = if with_ext { rel } else { rel.with_extension("") };
        let text = rel.to_str()?.replace('\\', "/");
        // 根目录下的文件没有文件夹可写；加上 `./` 也还是按名字找
        (wikilink::can_name(&text) && resolves(&text)).then_some(text)
    }
}

fn lower_name(name: Option<&std::ffi::OsStr>) -> String {
    name.map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn has_note_extension(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

fn parts(path: &Path) -> Vec<String> {
    path.components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

/// 按文字化简 `.` 和 `..`，不访问磁盘
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(out.components().next_back(), Some(Component::Normal(_))) || !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// 普通链接地址拆成路径和后面的 `?…#…`；网址、锚点、`mailto:` 之类返回 `None`
fn split_local(url: &str) -> Option<(&str, &str)> {
    let end = url.find(['#', '?']).unwrap_or(url.len());
    let (path, tail) = url.split_at(end);
    let path = path.trim();
    if path.is_empty() || path.starts_with("//") || path.starts_with("\\\\") {
        return None;
    }
    // `C:\…` 是盘符，其他 `xxx:` 开头的是协议
    let scheme = path.find(':').filter(|&i| i > 1 && path[..i].bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b)));
    scheme.is_none().then_some((path, tail))
}

/// 相对链接是从哪里算起的
#[derive(Clone, Copy, PartialEq, Eq)]
enum Base {
    Document,
    Root,
    Absolute,
}

/// 普通链接的路径指向的文件：先从文档所在文件夹算，那里没有再从工作区根目录算（和点击打开时一样）
fn resolve_path(path: &str, from: &Path, root: Option<&Path>, exists: &dyn Fn(&Path) -> bool) -> Option<(PathBuf, Base)> {
    let decoded = percent_decode(path);
    let p = PathBuf::from(decoded.replace('/', std::path::MAIN_SEPARATOR_STR));
    if p.is_absolute() {
        let full = normalize(&p);
        return exists(&full).then_some((full, Base::Absolute));
    }
    let here = normalize(&from.parent().unwrap_or(Path::new("")).join(&p));
    if exists(&here) {
        return Some((here, Base::Document));
    }
    let there = normalize(&root?.join(&p));
    exists(&there).then_some((there, Base::Root))
}

pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let hex = |b: Option<&u8>| b.and_then(|b| char::from(*b).to_digit(16)).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && let (Some(hi), Some(lo)) = (hex(bytes.get(i + 1)), hex(bytes.get(i + 2))) {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

/// 把路径写成链接地址。`all` 时连中文等非 ASCII 字符也写成 `%XX`（原来就这么写的才用）；`angle` 时在 `<…>` 里，空格和括号不用动
fn encode_path(path: &str, all: bool, angle: bool) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        let special = matches!(c, '%' | '#' | '?' | '<' | '>') || (!angle && (c.is_whitespace() || matches!(c, '(' | ')')));
        if special || (all && !c.is_ascii()) {
            let mut buf = [0; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// 从文件夹 `dir` 到 `to` 的相对路径（正斜杠）；不在同一个盘上返回 `None`
pub fn relative_path(dir: &Path, to: &Path) -> Option<String> {
    let (a, b): (Vec<_>, Vec<_>) = (dir.components().collect(), to.components().collect());
    let same = a.iter().zip(&b).take_while(|(x, y)| x.as_os_str().eq_ignore_ascii_case(y.as_os_str())).count();
    if same == 0 {
        return None;
    }
    let up = std::iter::repeat_n("..".to_string(), a.len() - same);
    let down = b[same..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned());
    Some(up.chain(down).collect::<Vec<_>>().join("/"))
}

/// 普通 Markdown 链接里指向 `to` 的地址
pub fn markdown_dest(dir: &Path, to: &Path) -> String {
    let rel = relative_path(dir, to).unwrap_or_else(|| to.to_string_lossy().replace('\\', "/"));
    encode_path(&rel, false, false)
}

// ---- 反向链接 ----

/// 判断文件值不值得细看：正文里提到过这个文件名（原样或 `%XX` 写法，不分大小写）
fn mention_filter(names: &[String]) -> Option<Regex> {
    let mut all: Vec<String> = Vec::new();
    for n in names.iter().filter(|n| !n.is_empty()) {
        for form in [n.clone(), encode_path(n, false, false), encode_path(n, true, false)] {
            let form = regex::escape(&form);
            if !all.contains(&form) {
                all.push(form);
            }
        }
    }
    if all.is_empty() {
        return None;
    }
    RegexBuilder::new(&all.join("|")).case_insensitive(true).size_limit(32 * 1024 * 1024).build().ok()
}

/// 没提到目标文档的文件，记的是路径、大小和修改时间合成的指纹。文件没变就不用再读
pub type Unrelated = HashSet<u64>;

fn fingerprint(path: &Path, stamp: FileStamp) -> u64 {
    let mut h = DefaultHasher::new();
    (path, stamp).hash(&mut h);
    h.finish()
}

/// 工作区里链接到 `target` 的文档和所在的行（不含它自己）。结果的形状和全局搜索一样。
/// `known` 是上一次扫描同一个 `target` 时返回的 [`Unrelated`]，第一次扫描给空的
pub fn backlinks(
    target: &Path,
    root: Option<&Path>,
    open_docs: &[OpenDocText],
    known: &Unrelated,
    cancelled: &dyn Fn() -> bool,
) -> (Vec<FileMatches>, Unrelated) {
    let entries = root.map(|r| search::collect_markdown_entries(r, cancelled)).unwrap_or_default();
    let files = Files::new(root, entries.iter().map(|(p, _)| p.clone()).collect());
    let mut unrelated = Unrelated::new();
    let stem = target.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(mention) = mention_filter(&[stem]) else {
        return Default::default();
    };
    let mut out = Vec::new();
    for (path, stamp) in &entries {
        if cancelled() {
            return Default::default();
        }
        if same_path(path, target) {
            continue;
        }
        let in_memory = open_docs.iter().find(|d| same_path(&d.path, path)).and_then(|d| d.text.clone());
        // 有未保存修改的看内存里的内容，不能按磁盘上的文件记
        let print = stamp.filter(|_| in_memory.is_none()).map(|s| fingerprint(path, s));
        if let Some(print) = print.filter(|p| known.contains(p)) {
            unrelated.insert(print);
            continue;
        }
        let Some(text) = in_memory.or_else(|| search::read_text(path)) else {
            continue;
        };
        if !mention.is_match(&text) {
            unrelated.extend(print);
            continue;
        }
        let body = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let points_here = |p: &Path| same_path(p, target);
        let hits: Vec<Range<usize>> = extract(body)
            .into_iter()
            .filter_map(|link| match link {
                Link::Wiki(w) => {
                    let to = files.resolve_wiki(&body[w.target.clone()], path)?;
                    (points_here(to) && !w.target.is_empty()).then(|| w.shown())
                }
                Link::Url { dest, url, .. } => {
                    let (p, _) = split_local(&url)?;
                    let (_, base) = resolve_path(p, path, root, &points_here)?;
                    // 文档旁边就有同名的文件时，点开的是那一个，不是根目录下的
                    let shadowed = base == Base::Root && resolve_path(p, path, None, &|f| f.exists()).is_some();
                    (!shadowed).then_some(dest)
                }
            })
            .collect();
        let lines = group_by_line(body, &hits);
        if !lines.is_empty() {
            out.push(FileMatches { path: path.clone(), lines });
        }
    }
    (out, unrelated)
}

fn group_by_line(text: &str, hits: &[Range<usize>]) -> Vec<LineMatch> {
    let mut out: Vec<LineMatch> = Vec::new();
    let (mut line, mut line_start) = (0usize, 0usize);
    let mut hits = hits.iter().peekable();
    while let Some(first) = hits.next() {
        while let Some(nl) = text[line_start..first.start].find('\n') {
            line += 1;
            line_start += nl + 1;
        }
        let end = text[line_start..].find('\n').map_or(text.len(), |i| line_start + i);
        let mut on_line = Vec::from([first]);
        while let Some(next) = hits.next_if(|h| h.start < end) {
            on_line.push(next);
        }
        let mut ranges: Vec<_> = on_line.into_iter().map(|r| r.start - line_start..r.end - line_start).collect();
        let content = text[line_start..end].trim_end_matches('\r');
        ranges.retain(|r| r.end <= content.len());
        if ranges.is_empty() {
            continue;
        }
        let (count, byte_col) = (ranges.len(), ranges[0].start);
        let char_col = content[..byte_col].chars().count();
        let (preview, preview_ranges) = search::make_preview(content, &ranges);
        out.push(LineMatch { line, char_col, byte_col, count, preview, ranges: preview_ranges, line_ranges: ranges });
    }
    out
}

// ---- 改名、移动之后更新链接 ----

/// 一次改名或移动：据此算出每篇文档里哪些链接要改
pub struct Relocation {
    old: PathBuf,
    new: PathBuf,
    root: Option<PathBuf>,
    before: Files,
    after: Files,
    mention: Option<Regex>,
    is_dir: bool,
}

impl Relocation {
    /// 文件（夹）已经从 `old` 挪到 `new` 之后调用；扫描一遍工作区
    pub fn scan(old: &Path, new: &Path, root: Option<&Path>) -> Self {
        let paths = root.map(|r| search::collect_markdown_files(r, &|| false)).unwrap_or_default();
        Self::new(old, new, root, paths, new.is_dir())
    }

    fn new(old: &Path, new: &Path, root: Option<&Path>, now: Vec<PathBuf>, is_dir: bool) -> Self {
        let then = now.iter().map(|p| remap_moved_path(p, new, old).unwrap_or_else(|| p.clone())).collect();
        let stem = |p: &Path| {
            let name = if is_dir { p.file_name() } else { p.file_stem() };
            name.map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
        };
        Self {
            old: old.to_path_buf(),
            new: new.to_path_buf(),
            root: root.map(Path::to_path_buf),
            before: Files::new(root, then),
            after: Files::new(root, now),
            // 新名字也要查：改成和别的文件同名后，原来指向那个文件的双链可能改指到这里
            mention: mention_filter(&[stem(old), stem(new)]),
            is_dir,
        }
    }

    /// 可能要改的文档（现在的路径）
    pub fn documents(&self) -> &[PathBuf] {
        self.after.paths()
    }

    fn worth_parsing(&self, text: &str, path: &Path) -> bool {
        if !text.contains("[[") && !text.contains("](") && !text.contains("]:") {
            return false;
        }
        path_within(path, &self.new)
            || self.mention.as_ref().is_some_and(|m| m.is_match(text))
            // 挪文件夹会改变同名文件的优先顺序，只写文件名的双链也可能受影响
            || (self.is_dir && text.contains("[["))
    }

    /// 改写 `path`（现在的路径）这篇文档里的链接，返回新内容和改了几处。没改到的字节不动
    pub fn rewrite(&self, text: &str, path: &Path) -> (String, usize) {
        if !self.worth_parsing(text, path) {
            return (text.to_string(), 0);
        }
        let was = remap_moved_path(path, &self.new, &self.old).unwrap_or_else(|| path.to_path_buf());
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        for link in extract(text) {
            let edit = match link {
                Link::Wiki(w) => self.wiki_edit(text, &w, &was, path),
                Link::Url { dest, url, angle } => {
                    let raw = &text[dest.clone()];
                    self.url_edit(raw, &url, angle, &was, path).map(|new| (dest, new))
                }
            };
            edits.extend(edit.filter(|(r, new)| text[r.clone()] != **new));
        }
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for (r, new) in &edits {
            out.push_str(&text[last..r.start]);
            out.push_str(new);
            last = r.end;
        }
        out.push_str(&text[last..]);
        (out, edits.len())
    }

    fn moved(&self, p: &Path) -> PathBuf {
        remap_moved_path(p, &self.old, &self.new).unwrap_or_else(|| p.to_path_buf())
    }

    fn wiki_edit(&self, text: &str, w: &WikiLink, was: &Path, now: &Path) -> Option<(Range<usize>, String)> {
        let target = &text[w.target.clone()];
        if target.trim().is_empty() {
            return None;
        }
        let expected = self.moved(self.before.resolve_wiki(target, was)?);
        if self.after.resolve_wiki(target, now).is_some_and(|p| same_path(p, &expected)) {
            return None;
        }
        let trimmed = target.trim();
        let with_dir = trimmed.contains(['/', '\\']);
        let with_ext = Path::new(trimmed)
            .extension()
            .zip(expected.extension())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b) || has_note_extension(Path::new(trimmed)));
        if let Some(name) = self.after.wiki_target(&expected, now, with_dir, with_ext) {
            return Some((w.target.clone(), name));
        }
        // 新名字里有 `#`、方括号之类，写不成双链，换成普通链接
        let heading = w.heading.as_ref().map_or("", |h| text[h.clone()].trim());
        let dest = markdown_dest(now.parent().unwrap_or(Path::new("")), &expected);
        let label = text[w.shown()].trim();
        Some((w.src.clone(), format!("[{label}]({dest}{})", anchor(heading))))
    }

    fn url_edit(&self, raw: &str, url: &str, angle: bool, was: &Path, now: &Path) -> Option<String> {
        let (path, tail) = split_local(url)?;
        // 改名之前存在：现在在新位置，或者没被挪动、还在原处
        let existed = |p: &Path| {
            let now = self.moved(p);
            now.exists() && (path_within(p, &self.old) || !path_within(p, &self.new))
        };
        let (target, base) = resolve_path(path, was, self.root.as_deref(), &existed)?;
        let expected = self.moved(&target);
        let still_there = |p: &Path| p.exists();
        if resolve_path(path, now, self.root.as_deref(), &still_there).is_some_and(|(p, b)| b == base && same_path(&p, &expected)) {
            return None;
        }
        let dir = now.parent().unwrap_or(Path::new(""));
        let new = match base {
            Base::Document => relative_path(dir, &expected),
            Base::Root => relative_path(self.root.as_deref()?, &expected).filter(|p| !p.starts_with("..")),
            Base::Absolute => None,
        }
        .unwrap_or_else(|| expected.to_string_lossy().replace('\\', "/"));
        let mut new = encode_path(&new, path.contains('%') && path.is_ascii(), angle);
        if path.ends_with(['/', '\\']) {
            new.push('/');
        }
        if path.starts_with("./") && !new.starts_with("..") {
            new.insert_str(0, "./");
        }
        if path.contains('\\') && !path.contains('/') {
            new = new.replace('/', "\\");
        }
        // `?…#…` 用原文里的写法接回去
        let raw_tail = if tail.is_empty() { "" } else { raw.find(['#', '?']).map_or(tail, |i| &raw[i..]) };
        Some(new + raw_tail)
    }
}

/// 双链里的标题写成普通链接的锚点（空的返回空）
fn anchor(heading: &str) -> String {
    if heading.is_empty() { String::new() } else { format!("#{}", encode_path(heading, false, false)) }
}

/// 把双链换成普通 Markdown 链接，导出前用：wikilink 不是 CommonMark，导出的文件里要能点。
/// `from` 是文档路径，没保存过的文档只能按文件名猜；`slug` 把标题文字换成导出文件里的锚点
pub fn to_markdown_links(text: &str, from: Option<&Path>, files: &Files, slug: &dyn Fn(&str) -> String) -> String {
    let links: Vec<WikiLink> =
        extract(text).into_iter().filter_map(|l| if let Link::Wiki(w) = l { Some(w) } else { None }).collect();
    if links.is_empty() {
        return text.to_string();
    }
    let dir = from.and_then(Path::parent);
    let mut out = String::with_capacity(text.len() + links.len() * 16);
    let mut last = 0;
    for w in links {
        out.push_str(&text[last..w.src.start]);
        last = w.src.end;
        let target = text[w.target.clone()].trim();
        let heading = w.heading.as_ref().map_or("", |h| text[h.clone()].trim());
        let resolved = files.resolve_wiki(target, from.unwrap_or(Path::new("")));
        let own = target.is_empty() || (resolved.is_some() && from.zip(resolved).is_some_and(|(a, b)| same_path(a, b)));
        let dest = if own {
            format!("#{}", encode_path(&slug(heading), false, false))
        } else {
            let file = match (resolved, dir) {
                (Some(p), Some(d)) => markdown_dest(d, p),
                (Some(p), None) => markdown_dest(Path::new(""), p),
                // 找不到的按写的名字给一个同目录的地址
                (None, _) if Path::new(target).extension().is_some() => encode_path(target, false, false),
                (None, _) => encode_path(&format!("{target}.md"), false, false),
            };
            format!("{file}{}", anchor(heading))
        };
        // 显示文本在双链里是纯文字，换成普通链接后不能变成别的语法
        let label = text[w.shown()].trim().replace("\\|", "|");
        out.push('[');
        for c in label.chars() {
            if c.is_ascii_punctuation() && !matches!(c, '.' | ',' | '/' | '-' | ':' | '\'' | '"' | '%' | ';' | '?') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push_str("](");
        out.push_str(&dest);
        out.push(')');
    }
    out.push_str(&text[last..]);
    out
}

/// 导出 HTML、PDF、Word 前统一调用：没有双链的原样返回，不扫描工作区
pub fn for_export(text: String, from: Option<&Path>, root: Option<&Path>) -> String {
    if wikilink::candidates(&text).is_empty() {
        return text;
    }
    let files = Files::scan(root, &|| false);
    to_markdown_links(&text, from, &files, &|heading| crate::export::html::slugify(heading, &mut Vec::new()))
}

#[cfg(test)]
mod tests;
