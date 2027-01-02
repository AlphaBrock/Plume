//! 只读地看历史：工作区的提交记录、一篇文档的历史、一次提交改了什么。
//!
//! Git 可以按仓库里的设置运行外部程序（签名检查、外部对比）。这里的命令都把它们关掉，
//! 对比也不用 `git diff` 的文字，只取原始内容由 Plume 自己比。

use std::collections::HashSet;
use std::path::Path;

use super::{Change, GitError, HISTORY_TIMEOUT, Repo, Result, classify, parse_changes, stream};

/// 一个文件的内容；没有这个文件时为空
type Content = Option<Vec<u8>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    pub parents: Vec<String>,
    pub author: String,
    pub time_ms: u64,
    /// 提交说明的第一行，可能为空
    pub subject: String,
}

/// 一篇文档的一个旧版本
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileVersion {
    pub commit: Commit,
    /// 它当时的位置（相对仓库根目录）；改过名的话和现在不一样
    pub path: String,
    /// 这次提交删掉了它
    pub deleted: bool,
}

/// 从哪里开始往回看。取到之后一直用同一个起点，途中有新提交也不会错位
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Start {
    head: Option<String>,
    upstream: Option<String>,
    /// 还没推送的
    pub local: HashSet<String>,
    /// 取回了、还没合并的
    pub remote: HashSet<String>,
    /// 只下载了一部分历史
    pub shallow: bool,
}

/// 每项之间用空字符隔开：提交说明里什么字符都可能有，只有它不会出现
const FORMAT: &str = "--format=%x01%H%x00%P%x00%an%x00%at%x00%s";
const FIELDS: usize = 5;

#[derive(Debug, PartialEq, Eq)]
enum Record {
    Commit(Commit),
    File { path: String, old_path: Option<String>, deleted: bool },
}

/// 一段一段读 `git log -z` 的输出
#[derive(Default)]
struct Parser {
    rest: Vec<u8>,
    commit: Vec<String>,
    file: Vec<String>,
}

impl Parser {
    fn feed(&mut self, bytes: &[u8], mut found: impl FnMut(Record)) {
        for &byte in bytes {
            if byte != 0 {
                self.rest.push(byte);
                continue;
            }
            let field = String::from_utf8_lossy(&std::mem::take(&mut self.rest)).into_owned();
            self.field(field).into_iter().for_each(&mut found);
        }
    }

    fn field(&mut self, field: String) -> Option<Record> {
        if matches!(self.commit.len(), 0 | FIELDS) {
            if let Some(id) = field.strip_prefix('\u{1}') {
                self.commit = vec![id.to_string()];
                self.file.clear();
                return None;
            }
            return self.file_field(field);
        }
        self.commit.push(field);
        let [id, parents, author, time, subject] = &self.commit[..] else { return None };
        Some(Record::Commit(Commit {
            id: id.clone(),
            parents: parents.split_whitespace().map(String::from).collect(),
            author: author.clone(),
            time_ms: time.parse::<u64>().unwrap_or(0).saturating_mul(1000),
            subject: subject.clone(),
        }))
    }

    /// 提交后面跟着的改动：`M`、`路径`；改名是 `R100`、`旧路径`、`新路径`；合并时每个父提交一个字母，如 `MM`
    fn file_field(&mut self, field: String) -> Option<Record> {
        let field = if self.file.is_empty() { field.trim_start_matches('\n').to_string() } else { field };
        if field.is_empty() {
            return None;
        }
        self.file.push(field);
        let renamed = self.file[0].as_bytes().get(1).is_some_and(u8::is_ascii_digit);
        if self.file.len() < if renamed { 3 } else { 2 } {
            return None;
        }
        let path = self.file.pop()?;
        let old_path = if renamed { self.file.pop() } else { None };
        let deleted = self.file.pop()?.starts_with('D');
        Some(Record::File { path, old_path, deleted })
    }
}

impl Repo<'_> {
    fn log_command(&self, args: &[&str]) -> Vec<String> {
        // 仓库里的设置会让第一个提交不列出文件；说明按仓库设置的编码输出
        let fixed = ["--literal-pathspecs", "-c", "log.showRoot=true", "log", "-z", FORMAT, "--encoding=UTF-8"];
        let safe = ["--no-show-signature", "--no-ext-diff", "--no-textconv"];
        fixed.iter().chain(&safe).chain(args).map(|s| s.to_string()).collect()
    }

    /// 本机文件在仓库里的路径；不在仓库里时为 `None`
    pub fn path_of(&self, file: &Path) -> Option<String> {
        let mut parts = file.components();
        for root in self.root.components() {
            parts.next().filter(|p| p.as_os_str().eq_ignore_ascii_case(root.as_os_str()))?;
        }
        let parts: Vec<_> = parts.map(|p| p.as_os_str().to_string_lossy()).collect();
        (!parts.is_empty()).then(|| parts.join("/"))
    }

    pub fn history_start(&self) -> Result<Start> {
        let commit = |name: &str| self.maybe(&["rev-parse", "--verify", "--quiet", &format!("{name}^{{commit}}")]);
        let head = commit("HEAD")?;
        // 没有在任何分支上时照样能看，只是没有对应的远端分支
        let upstream = match self.branch() {
            Ok(branch) => match self.remote(&branch)? {
                Some((remote, _)) => self.upstream(&branch, &remote)?,
                None => None,
            },
            Err(GitError::DetachedHead) => None,
            Err(err) => return Err(err),
        };
        let upstream = upstream.map(|name| commit(&name)).transpose()?.flatten();
        let mut start = Start { head, upstream, ..Start::default() };
        if let (Some(head), Some(up)) = (&start.head, &start.upstream)
            && head != up
        {
            for line in self.text(&["rev-list", "--left-right", &format!("{head}...{up}")])?.lines() {
                let (side, id) = line.split_at_checked(1).unwrap_or_default();
                let ids = if side == "<" { &mut start.local } else { &mut start.remote };
                ids.insert(id.to_string());
            }
        }
        start.shallow = self.text(&["rev-parse", "--is-shallow-repository"])? == "true";
        Ok(start)
    }

    /// 从新到旧取一批提交，跳过前 `skip` 个。返回的比 `count` 少就是到头了。
    /// 工作区是子文件夹时只算它里面的，父提交也换成列表里有的，这样连线不会断
    pub fn log(&self, start: &Start, skip: usize, count: usize) -> Result<Vec<Commit>> {
        let tips: Vec<&str> = start.head.iter().chain(&start.upstream).map(String::as_str).collect();
        if tips.is_empty() {
            return Ok(Vec::new());
        }
        let (skip, count) = (format!("--skip={skip}"), format!("--max-count={count}"));
        let mut args = vec!["--topo-order", "--parents", &skip, &count];
        if !self.scope.is_empty() {
            // 不然合并时没留下对方内容的那一边会整段不见
            args.push("--simplify-merges");
        }
        args.extend(tips);
        args.push("--");
        args.extend((!self.scope.is_empty()).then_some(self.scope.as_str()));
        let mut commits = Vec::new();
        self.read_log(&args, &mut |records| {
            commits.extend(records.into_iter().filter_map(|r| if let Record::Commit(c) = r { Some(c) } else { None }));
        })?;
        Ok(commits)
    }

    /// 能不能分批取。子文件夹的历史每次都要从头算一遍，一次取完更快
    pub fn log_in_batches(&self) -> bool {
        self.scope.is_empty()
    }

    /// 改过这篇文档的提交，从新到旧，包括改名以前的。要翻遍所有提交，所以找到一些就交出来一些
    pub fn file_log(&self, path: &str, found: &mut dyn FnMut(Vec<FileVersion>)) -> Result<()> {
        if !self.has_commits()? {
            return Ok(());
        }
        let mut last: Option<Commit> = None;
        // `-c`：合并时两边都改过这篇文档的才有改动，只是原样取了一边的没有，跳过
        self.read_log(&["--follow", "-c", "--name-status", "HEAD", "--", path], &mut |records| {
            let mut versions = Vec::new();
            for record in records {
                match record {
                    Record::Commit(commit) => last = Some(commit),
                    Record::File { path, deleted, .. } => {
                        versions.extend(last.take().map(|commit| FileVersion { commit, path, deleted }));
                    }
                }
            }
            if !versions.is_empty() {
                found(versions);
            }
        })
    }

    fn read_log(&self, args: &[&str], found: &mut dyn FnMut(Vec<Record>)) -> Result<()> {
        let mut parser = Parser::default();
        let mut command = self.command(&self.log_command(args));
        let (code, stderr) = stream(&mut command, HISTORY_TIMEOUT, self.cancel, &mut |bytes| {
            let mut records = Vec::new();
            parser.feed(bytes, |r| records.push(r));
            found(records);
        })?;
        if code == Some(0) { Ok(()) } else { Err(classify(&stderr)) }
    }

    /// 这次提交改了工作区里的哪些文件；合并是和第一个父提交比，也就是合并带进来了什么
    pub fn commit_files(&self, id: &str) -> Result<Vec<Change>> {
        let before = format!("{id}^1");
        let has_parent = self.maybe(&["rev-parse", "--verify", "--quiet", &before])?.is_some();
        let mut args = vec!["--literal-pathspecs", "diff-tree", "-r", "-z", "--name-status", "--no-renames", "--no-commit-id"];
        args.extend(if has_parent { [before.as_str(), id] } else { ["--root", id] });
        args.push("--");
        args.extend((!self.scope.is_empty()).then_some(self.scope.as_str()));
        Ok(parse_changes(&self.bytes(&args)?))
    }

    /// 一次提交前后，某个文件的内容
    pub fn sides(&self, id: &str, path: &str) -> Result<(Content, Content)> {
        Ok((self.content(Some(&format!("{id}^1")), path)?, self.content(Some(id), path)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_output_is_read_in_any_pieces() {
        let text = "\u{1}aa~bb cc~张三~1700000000~说明 \"x\" | 🎉~\nMM~n/[1].md~\
                    \u{1}bb~dd~~1700000000~~\nR100~旧 名.md~n/[1].md~\
                    \u{1}cc~~b~bad~merge~~\
                    \u{1}dd~~b~1~\u{1}odd~\nD~x~".replace('~', "\0");
        let commit = |id: &str, parents: &[&str], author: &str, time_ms, subject: &str| {
            let parents = parents.iter().map(|p| p.to_string()).collect();
            Record::Commit(Commit { id: id.into(), parents, author: author.into(), time_ms, subject: subject.into() })
        };
        let file = |path: &str, old: Option<&str>, deleted| Record::File { path: path.into(), old_path: old.map(Into::into), deleted };
        let expected = [
            commit("aa", &["bb", "cc"], "张三", 1_700_000_000_000, "说明 \"x\" | 🎉"),
            file("n/[1].md", None, false),
            commit("bb", &["dd"], "", 1_700_000_000_000, ""),
            file("n/[1].md", Some("旧 名.md"), false),
            commit("cc", &[], "b", 0, "merge"),
            commit("dd", &[], "b", 1000, "\u{1}odd"),
            file("x", None, true),
        ];
        for size in [1, 3, 7, 1000] {
            let mut parser = Parser::default();
            let mut records = Vec::new();
            text.as_bytes().chunks(size).for_each(|chunk| parser.feed(chunk, |r| records.push(r)));
            assert_eq!(records, expected, "{size}");
        }
    }
}
