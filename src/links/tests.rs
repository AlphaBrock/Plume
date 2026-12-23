use std::fs;
use std::path::{Path, PathBuf};

use crate::links::*;
use crate::storage::fileio;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("plume-links-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        p
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))
    }

    /// 改名或移动后改写全部文档，返回一共改了几处
    fn relocate(&self, old: &str, new: &str) -> usize {
        let (old, new) = (self.path(old), self.path(new));
        fs::create_dir_all(new.parent().unwrap()).unwrap();
        fs::rename(&old, &new).unwrap();
        let r = Relocation::scan(&old, &new, Some(&self.0));
        r.documents()
            .iter()
            .map(|p| crate::search::edit_file(p, |text| r.rewrite(text, p)).unwrap())
            .sum()
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn urls(text: &str) -> Vec<String> {
    extract(text)
        .into_iter()
        .map(|l| match l {
            Link::Wiki(w) => w.url(text),
            Link::Url { dest, .. } => text[dest].to_string(),
        })
        .collect()
}

#[test]
fn extracts_every_kind_of_link_with_exact_ranges() {
    assert_eq!(
        urls("[a](b.md) ![图 [1]](<c d.png> \"题\") [[w|x]] [空]() [**粗** `](`](e\\(1\\).md)\n\n[r]: ../r.md 'T'\n[r] <https://e.com> https://e.com\n"),
        ["b.md", "c d.png", "[[w]]", "e\\(1\\).md", "../r.md"]
    );
    assert!(urls("```\n[a](b.md) [[c]]\n```\n`[a](b.md)`\n").is_empty());
    // CRLF 文件里的偏移也对得上
    assert_eq!(urls("甲\r\n\r\n[a](b.md)\r\n\r\n- [[c]]\r\n"), ["b.md", "[[c]]"]);
}

#[test]
fn extract_agrees_on_long_documents_parsed_in_chunks() {
    let mut text = String::new();
    for i in 0..9000 {
        text.push_str(&format!("# 标题 {i}\n\n正文 [[n{i}]] 和 [x](d/{i}.md)，`[[不算]]`。{}\n\n", "字".repeat(20)));
    }
    assert!(text.len() > 512 * 1024);
    let found = urls(&text);
    assert_eq!(found.len(), 18000);
    assert_eq!(found[17999], "d/8999.md");
}

#[test]
fn wikilinks_prefer_the_same_folder_then_the_shallowest() {
    let root = Path::new(if cfg!(windows) { "C:\\w" } else { "/w" });
    let p = |s: &str| root.join(s.replace('/', std::path::MAIN_SEPARATOR_STR));
    let files = Files::new(Some(root), ["b/n.md", "a/n.md", "n.md", "a/x.md", "z/deep/only.md", "a/v1.2.md"].map(p).to_vec());
    let to = |t: &str, from: &str| files.resolve_wiki(t, &p(from)).map(Path::to_path_buf);
    assert_eq!(to("n", "a/x.md"), Some(p("a/n.md")));
    assert_eq!(to("N.md", "a/x.md"), Some(p("a/n.md")));
    assert_eq!(to("n", "z/deep/only.md"), Some(p("n.md")));
    assert_eq!(to("b/n", "a/x.md"), Some(p("b/n.md")));
    assert_eq!(to("deep/only", "a/x.md"), Some(p("z/deep/only.md")));
    assert_eq!(to("../n", "a/x.md"), Some(p("n.md")));
    assert_eq!(to("v1.2", "n.md"), Some(p("a/v1.2.md")));
    assert_eq!(to("没有", "n.md"), None);
    assert_eq!(to("", "a/x.md"), Some(p("a/x.md")));
    // 补全时给最短的、确实能指到那里的写法
    let name = |t: &str, from: &str| files.wiki_name(&p(t), &p(from));
    assert_eq!(name("z/deep/only.md", "n.md").as_deref(), Some("only"));
    assert_eq!(name("b/n.md", "a/x.md").as_deref(), Some("b/n"));
    // 根目录下的同名文件从 a/ 里指不过去时没有可用的双链写法
    assert_eq!(name("n.md", "a/x.md"), None);
}

#[test]
fn finds_backlinks_of_both_kinds() {
    let d = Dir::new("back");
    let target = d.write("笔记/目标 文件.md", "自己 [[目标 文件]] 不算");
    d.write("a.md", "第一行\n看 [[目标 文件#节|别名]]，还有 [x](笔记/%E7%9B%AE%E6%A0%87%20%E6%96%87%E4%BB%B6.md#s)\n\n`[[目标 文件]]`\n");
    d.write("笔记/b.md", "[r]: <目标 文件.md>\n");
    d.write("c.md", "只是提到 目标 文件 而已，[[别的]]\n");
    let dirty = d.write("d.md", "还没链接");
    let open = [OpenDocText { path: dirty, text: Some("改成 [[目标 文件]]".into()) }];
    let scan = |open: &[OpenDocText], known: &Unrelated| backlinks(&target, Some(&d.0), open, known, &|| false);
    let (found, known) = scan(&open, &Unrelated::new());
    let names: Vec<_> = found.iter().map(|f| f.path.file_name().unwrap().to_str().unwrap()).collect();
    assert_eq!(names, ["a.md", "d.md", "b.md"]);
    let line = &found[0].lines[0];
    assert_eq!((found[0].lines.len(), line.line, line.char_col, line.ranges.len()), (1, 1, 12, 2));
    assert_eq!(&line.preview[line.ranges[0].clone()], "别名");
    // 只有 c.md 是读过、没提到也没有未保存修改的；c.md 正文提到了名字，所以一个都没记
    assert!(known.is_empty());
    assert!(backlinks(&target, Some(&d.0), &[], &known, &|| true).0.is_empty());

    // 没提到的文件记下来，不再读；变了的重读，未保存的修改随时算数
    let (found, known) = scan(&[], &known);
    assert_eq!((found.len(), known.len()), (2, 1));
    let (found, again) = scan(&[], &known);
    assert_eq!((found.len(), &again), (2, &known));
    assert_eq!(scan(&open, &known).0.len(), 3);
    d.write("d.md", "存盘了：[[目标 文件]]");
    let (found, known) = scan(&[], &known);
    assert_eq!((found.len(), known.len()), (3, 0));
}

#[test]
fn a_file_next_to_the_document_wins_over_the_one_at_the_root() {
    let d = Dir::new("back-near");
    let top = d.write("README.md", "");
    let near = d.write("sub/README.md", "");
    d.write("sub/x.md", "[说明](README.md)\n");
    d.write("other/y.md", "[说明](README.md)\n");
    let names = |target: &Path| -> Vec<String> {
        let (found, _) = backlinks(target, Some(&d.0), &[], &Unrelated::new(), &|| false);
        found.iter().map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned()).collect()
    };
    assert_eq!(names(&top), ["y.md"], "旁边没有同名文件时才算到根目录");
    assert_eq!(names(&near), ["x.md"]);
}

#[test]
fn renaming_updates_wikilinks_and_relative_links() {
    let d = Dir::new("rename");
    d.write("旧名.md", "自己 [[旧名#节]]\n");
    d.write("a.md", "[[旧名]] [[旧名.md#节|别名]] ![[旧名]] `[[旧名]]`\n[x](旧名.md#节) [y](./旧名.md \"题\") [z](%E6%97%A7%E5%90%8D.md)\n");
    d.write("sub/b.md", "[u](../旧名.md?q=1#s) <a href=\"../旧名.md\"> [[别的]]\n");
    d.write("别的.md", "");
    assert_eq!(d.relocate("旧名.md", "新 名(1).md"), 7);
    assert_eq!(d.read("新 名(1).md"), "自己 [[新 名(1)#节]]\n");
    assert_eq!(
        d.read("a.md"),
        "[[新 名(1)]] [[新 名(1).md#节|别名]] ![[旧名]] `[[旧名]]`\n[x](新%20名%281%29.md#节) [y](./新%20名%281%29.md \"题\") [z](%E6%96%B0%20%E5%90%8D%281%29.md)\n"
    );
    assert_eq!(d.read("sub/b.md"), "[u](../新%20名%281%29.md?q=1#s) <a href=\"../旧名.md\"> [[别的]]\n");
}

#[test]
fn moving_a_document_fixes_its_own_links_too() {
    let d = Dir::new("move");
    d.write("img/p.png", "x");
    d.write("other.md", "[[doc]] [d](doc.md)\n");
    d.write("doc.md", "![p](img/p.png) [o](other.md) [没有](gone.md) [[other]] [w](https://e.com/other.md) [h](#x)\n");
    assert_eq!(d.relocate("doc.md", "a/b/doc.md"), 3);
    assert_eq!(
        d.read("a/b/doc.md"),
        "![p](../../img/p.png) [o](../../other.md) [没有](gone.md) [[other]] [w](https://e.com/other.md) [h](#x)\n"
    );
    // 只写文件名的双链挪了位置照样指得到，不用改
    assert_eq!(d.read("other.md"), "[[doc]] [d](a/b/doc.md)\n");
}

#[test]
fn moving_a_folder_keeps_links_inside_it() {
    let d = Dir::new("folder");
    d.write("old/x.md", "[y](y.md) [[old/y]] [up](../top.md)\n");
    d.write("old/y.md", "");
    d.write("top.md", "[x](old/x.md) [dir](old/) [[old/x|X]]\n");
    assert_eq!(d.relocate("old", "deep/new"), 5);
    assert_eq!(d.read("deep/new/x.md"), "[y](y.md) [[deep/new/y]] [up](../../top.md)\n");
    assert_eq!(d.read("top.md"), "[x](deep/new/x.md) [dir](deep/new/) [[deep/new/x|X]]\n");
}

#[test]
fn renaming_onto_a_used_name_keeps_old_links_pointing_where_they_did() {
    let d = Dir::new("shadow");
    d.write("a/x.md", "[[n]]\n");
    d.write("b/n.md", "");
    d.write("a/m.md", "");
    assert_eq!(d.relocate("a/m.md", "a/n.md"), 1);
    assert_eq!(d.read("a/x.md"), "[[b/n]]\n");
}

#[test]
fn names_a_wikilink_cannot_hold_become_plain_links() {
    let d = Dir::new("hash");
    d.write("c.md", "");
    d.write("a.md", "[[c]] [[c#节|别名]]\n");
    assert_eq!(d.relocate("c.md", "C#笔记.md"), 2);
    assert_eq!(d.read("a.md"), "[c](C%23笔记.md) [别名](C%23笔记.md#节)\n");
}

#[test]
fn rewriting_leaves_every_other_byte_alone() {
    let d = Dir::new("bytes");
    d.write("n.md", "");
    let text = "\u{feff}甲\r\n[[n]]\n\t乙  \r\n";
    let gbk = fileio::encode_text("中文 [[n]]\r\n没换行", fileio::TextEncoding::Gbk).into_owned();
    fs::write(d.path("a.md"), text).unwrap();
    fs::write(d.path("g.md"), &gbk).unwrap();
    assert_eq!(d.relocate("n.md", "新.md"), 2);
    assert_eq!(d.read("a.md"), text.replace("[[n]]", "[[新]]"));
    let expected = fileio::encode_text("中文 [[新]]\r\n没换行", fileio::TextEncoding::Gbk).into_owned();
    assert_eq!(fs::read(d.path("g.md")).unwrap(), expected);
}

#[test]
fn exports_wikilinks_as_plain_links() {
    let root = Path::new(if cfg!(windows) { "C:\\w" } else { "/w" });
    let from = root.join("a").join("x.md");
    let files = Files::new(Some(root), vec![from.clone(), root.join("我的 笔记.md")]);
    let conv = |t: &str| to_markdown_links(t, Some(&from), &files, &|h| h.replace(' ', "-"));
    assert_eq!(conv("见 [[我的 笔记#节 一|*别名*]]。"), "见 [\\*别名\\*](../我的%20笔记.md#节%20一)。");
    assert_eq!(conv("[[#本 节]] [[x#本 节]]"), "[\\#本 节](#本-节) [x\\#本 节](#本-节)");
    assert_eq!(conv("[[没有]] `[[x]]`"), "[没有](没有.md) `[[x]]`");
    assert_eq!(conv("| a |\n| - |\n| [[我的 笔记\\|字]] |\n"), "| a |\n| - |\n| [字](../我的%20笔记.md) |\n");
}
