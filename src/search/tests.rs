use std::fs;

use super::*;

fn m(query: &str, case_sensitive: bool, whole_word: bool, regex: bool) -> Matcher {
    Matcher::new(query, &SearchOptions { case_sensitive, whole_word, regex })
        .unwrap()
        .unwrap()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("plume-search-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn empty_query_and_bad_regex() {
    assert!(Matcher::new("", &SearchOptions::default()).unwrap().is_none());
    assert!(Matcher::new("a(", &SearchOptions { regex: true, ..Default::default() }).is_err());
    // 普通模式下正则符号按字面匹配
    assert_eq!(m("a(", false, false, false).find("x a( y"), vec![2..4]);
}

#[test]
fn case_sensitivity_including_unicode() {
    assert_eq!(m("rust", false, false, false).find("Rust RUST rust").len(), 3);
    assert_eq!(m("rust", true, false, false).find("Rust RUST rust"), vec![10..14]);
    // 非 ASCII 大小写也按字符折叠，范围是原文的字节范围
    assert_eq!(m("straße", false, false, false).find("STRASSE Straße"), vec![8..15]);
    assert_eq!(m("émile", false, false, false).find("ÉMILE"), vec![0..6]);
}

#[test]
fn whole_word_matches_find_panel_rules() {
    let mm = m("cat", false, true, false);
    assert_eq!(mm.find("cat concat cat_x cats (cat)"), vec![0..3, 23..26]);
    // 前一处不是整词时不能吞掉紧挨着的整词命中
    assert_eq!(m("aa", false, true, false).find("aaa aa"), vec![4..6]);
    // 汉字也算单词字符
    assert!(m("猫", false, true, false).find("小猫").is_empty());
    assert_eq!(m("猫", false, true, false).find("猫 狗"), vec![0..3]);
}

#[test]
fn regex_mode_and_empty_matches() {
    let mm = m(r"v\d+", false, false, true);
    assert_eq!(mm.find("v1 and V22"), vec![0..2, 7..10]);
    // 空匹配不算命中，也不会死循环
    for empty in ["x*", "^", "$", r"\b", "", "(?:)", "a{0}"] {
        if let Some(m) = Matcher::new(empty, &SearchOptions { regex: true, ..Default::default() }).unwrap() {
            assert!(m.find("abc\n\ndef").is_empty(), "{empty}");
        }
    }
    assert_eq!(m("a*", false, false, true).find("baab a"), vec![1..3, 5..6]);
    assert_eq!(m("^#", false, false, true).find("# t"), vec![0..1]);
}

#[test]
fn search_text_reports_lines_columns_and_crlf() {
    let text = "\u{feff}# 标题\r\nfirst foo\r\n\r\n\tindent foo foo\r\n";
    let lines = search_text(text, &m("foo", false, false, false), 100);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].line, 1);
    assert_eq!((lines[0].byte_col, lines[0].char_col), (6, 6));
    assert_eq!(lines[0].preview, "first foo");
    assert_eq!(lines[0].ranges, vec![6..9]);
    assert_eq!(lines[1].line, 3);
    assert_eq!(lines[1].count, 2);
    // 行首缩进不进预览，范围随之平移
    assert_eq!(lines[1].preview, "indent foo foo");
    assert_eq!(lines[1].ranges, vec![7..10, 11..14]);
    // `$` 能在 CRLF 行尾生效
    let lines = search_text(text, &m("foo$", false, false, true), 100);
    assert_eq!(lines.iter().map(|l| l.line).collect::<Vec<_>>(), vec![1, 3]);
}

#[test]
fn long_lines_are_trimmed_around_the_match() {
    let line = format!("{}needle{}", "a".repeat(100), "b".repeat(300));
    let lines = search_text(&line, &m("needle", false, false, false), 10);
    let p = &lines[0].preview;
    assert!(p.starts_with('…') && p.ends_with('…'));
    let r = lines[0].ranges[0].clone();
    assert_eq!(&p[r], "needle");
    assert!(p.chars().count() <= PREVIEW_CHARS + 2);
}

#[test]
fn search_text_respects_limit() {
    let text = "x\nx\nx\nx\n";
    assert_eq!(search_text(text, &m("x", false, false, false), 2).len(), 2);
}

#[test]
fn replace_in_text_keeps_untouched_bytes() {
    let text = "foo bar\r\nbaz\nfoo foo\r\n";
    let (out, n) = replace_in_text(text, &m("foo", false, false, false), "qux");
    assert_eq!(n, 3);
    assert_eq!(out, "qux bar\r\nbaz\nqux qux\r\n");
    // 没命中原样返回
    let (same, n) = replace_in_text(text, &m("zzz", false, false, false), "q");
    assert_eq!((same.as_str(), n), (text, 0));
}

#[test]
fn regex_replacement_expands_groups_but_literal_does_not() {
    let (out, n) = replace_in_text("v1.2 v3.4", &m(r"v(\d)\.(\d)", false, false, true), "$2.$1");
    assert_eq!((out.as_str(), n), ("2.1 4.3", 2));
    let (out, _) = replace_in_text("price", &m("price", false, false, false), "$1 each");
    assert_eq!(out, "$1 each");
}

#[test]
fn replace_in_file_preserves_bom_and_mixed_line_endings() {
    let dir = temp_dir("replace");
    let path = dir.join("doc.md");
    let original = "\u{feff}alpha\r\nbeta alpha\nunchanged\r\n".as_bytes();
    fs::write(&path, original).unwrap();
    let n = replace_in_file(&path, &m("alpha", true, false, false), "omega").unwrap();
    assert_eq!(n, 2);
    assert_eq!(
        fs::read(&path).unwrap(),
        "\u{feff}omega\r\nbeta omega\nunchanged\r\n".as_bytes()
    );
    // 没命中时不写盘
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(replace_in_file(&path, &m("nothing", true, false, false), "x").unwrap(), 0);
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn replace_in_gbk_file_keeps_gbk() {
    let dir = temp_dir("replace-gbk");
    let path = dir.join("doc.md");
    // GBK：“中文 abc\r\n中文”
    let original = [0xd6, 0xd0, 0xce, 0xc4, b' ', b'a', b'b', b'c', b'\r', b'\n', 0xd6, 0xd0, 0xce, 0xc4];
    fs::write(&path, original).unwrap();
    assert_eq!(replace_in_file(&path, &m("中文", true, false, false), "段落").unwrap(), 2);
    // “段落”的 GBK 是 b6ce c2e4；其余字节和换行原样
    assert_eq!(
        fs::read(&path).unwrap(),
        [0xb6, 0xce, 0xc2, 0xe4, b' ', b'a', b'b', b'c', b'\r', b'\n', 0xb6, 0xce, 0xc2, 0xe4]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn oversized_files_are_reported_as_skipped() {
    let dir = temp_dir("skip-big");
    let big = dir.join("big.md");
    let f = fs::File::create(&big).unwrap();
    f.set_len(MAX_FILE_BYTES + 1).unwrap();
    fs::write(dir.join("ok.md"), "x\n").unwrap();
    let res = search_workspace(Some(&dir), &m("x", false, false, false), &[], &|| false);
    assert_eq!(res.files.len(), 1);
    assert_eq!(res.skipped, vec![big]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn workspace_scan_ignores_hidden_build_dirs_and_uses_open_docs() {
    let dir = temp_dir("scan");
    fs::create_dir_all(dir.join("notes/sub")).unwrap();
    fs::create_dir_all(dir.join(".git")).unwrap();
    fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
    fs::create_dir_all(dir.join("target")).unwrap();
    fs::write(dir.join("a.md"), "hello world\n").unwrap();
    fs::write(dir.join("notes/sub/b.markdown"), "nothing\nHello again\n").unwrap();
    fs::write(dir.join("notes/image.png"), "hello").unwrap();
    fs::write(dir.join(".git/c.md"), "hello").unwrap();
    fs::write(dir.join("node_modules/pkg/readme.md"), "hello").unwrap();
    fs::write(dir.join("target/d.md"), "hello").unwrap();
    fs::write(dir.join("notes/draft.md.tmp"), "hello").unwrap();
    // GBK 的“中”后面跟 hello：认得出，要搜到
    fs::write(dir.join("gbk.md"), [0xd6, 0xd0, b'h', b'e', b'l', b'l', b'o']).unwrap();
    // 既不是 UTF-8 也不是 GBK：记为没有搜索
    fs::write(dir.join("notes/bad.md"), [b'h', b'e', b'l', b'l', b'o', 0xff]).unwrap();

    let files = collect_markdown_files(&dir, &|| false);
    let names: Vec<String> = files
        .iter()
        .map(|p| p.strip_prefix(&dir).unwrap().to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(names, vec!["a.md", "gbk.md", "notes/bad.md", "notes/sub/b.markdown"]);

    // a.md 已打开且未保存：搜内存内容
    let open = vec![OpenDocText { path: dir.join("a.md"), text: Some("unsaved hello\nhello\n".into()) }];
    let res = search_workspace(Some(&dir), &m("hello", false, false, false), &open, &|| false);
    assert_eq!(res.files.len(), 3);
    assert_eq!(res.files[0].path, dir.join("a.md"));
    assert_eq!(res.files[0].lines.len(), 2);
    assert_eq!(res.files[1].path, dir.join("gbk.md"));
    assert_eq!(res.files[1].lines[0].preview, "中hello");
    assert_eq!(res.files[2].lines[0].line, 1);
    assert_eq!(res.match_count(), 4);
    assert_eq!(res.skipped, vec![dir.join("notes/bad.md")]);
    assert!(!res.truncated);
    // 取消后不再扫描
    let res = search_workspace(Some(&dir), &m("hello", false, false, false), &[], &|| true);
    assert!(res.files.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hitting_the_line_limit_is_reported_even_in_the_last_file() {
    let line_doc = |n: usize| vec![OpenDocText { path: PathBuf::from("big.md"), text: Some("x\n".repeat(n)) }];
    let run = |docs: &[OpenDocText]| search_workspace(None, &m("x", false, false, false), docs, &|| false);
    // 刚好用满不算截断，多一行才算；这时后面没有别的文件也要说明
    let full = run(&line_doc(MAX_MATCHED_LINES));
    assert_eq!((full.files[0].lines.len(), full.truncated), (MAX_MATCHED_LINES, false));
    let over = run(&line_doc(MAX_MATCHED_LINES + 1));
    assert_eq!((over.files[0].lines.len(), over.truncated), (MAX_MATCHED_LINES, true));
    // 第一个文件刚好用满，后面的文件还有命中
    let mut two = line_doc(MAX_MATCHED_LINES);
    two.push(OpenDocText { path: PathBuf::from("next.md"), text: Some("x\n".into()) });
    let two = run(&two);
    assert_eq!((two.files.len(), two.truncated), (1, true));
}

#[test]
#[allow(clippy::single_range_in_vec_init)]
fn matches_run_over_the_whole_text_like_in_the_editor() {
    let lines = |text: &str, query: &str| -> Vec<(usize, usize)> {
        search_text(text, &m(query, false, false, true), 100).iter().map(|l| (l.line, l.count)).collect()
    };
    // 换行符写不写 `\r` 结果一样
    for text in ["one\ntwo\n\nthree  \n", "one\r\ntwo\r\n\r\nthree  \r\n"] {
        assert_eq!(lines(text, r"one\ntwo"), vec![(0, 1)]);
        assert_eq!(lines(text, r"two\s+three"), vec![(1, 1)]);
        assert_eq!(lines(text, "^t"), vec![(1, 1), (3, 1)]);
        assert_eq!(lines(text, "o$"), vec![(1, 1)]);
        assert_eq!(lines(text, "one.*"), vec![(0, 1)]);
        assert_eq!(lines(text, "one.two"), vec![], "`.` 不跨行");
        assert_eq!(lines(text, "(?s)one.two"), vec![(0, 1)]);
        assert_eq!(lines(text, r"\n"), vec![(0, 1), (1, 1), (2, 1), (3, 1)]);
        assert_eq!(lines(text, r"[ \t]+$"), vec![(3, 1)]);
    }
    // 跨行的命中只标到行尾，只命中换行符的没有可标的
    let hit = search_text("say one\ntwo", &m(r"one\ntwo", false, false, true), 9).remove(0);
    assert_eq!((hit.preview.as_str(), hit.ranges, hit.line_ranges), ("say one", vec![4..7], vec![4..7]));
    let hit = search_text("say\n", &m(r"\n", false, false, true), 9).remove(0);
    assert_eq!((hit.preview.as_str(), hit.ranges, hit.count, hit.char_col), ("say", vec![], 1, 3));
}

#[test]
fn whole_word_applies_to_the_whole_pattern() {
    // 每个分支都要整词，前一个分支不够长时换后一个
    assert_eq!(m("foo|bar", false, true, true).find("foo foobar bar"), vec![0..3, 11..14]);
    assert_eq!(m("cat|catalog", false, true, true).find("catalog"), vec![0..7]);
    assert_eq!(m(r"\w+?", false, true, true).find("abc"), vec![0..3]);
    // 头尾是标点的
    assert_eq!(m(r"\(x\)", false, true, true).find("call (x) end"), vec![5..8]);
    assert_eq!(m("c++", false, true, false).find("c++ xc++ c++"), vec![0..3, 9..12]);
    // 以注释结尾的 (?x) 表达式不会把补上的右括号注释掉
    assert_eq!(m("(?x)ab # c", false, true, true).find("ab abc"), vec![0..2]);
    assert!(m("中文", false, true, true).find("中文字").is_empty());
    assert_eq!(m("中文", false, true, true).find("（中文）"), vec![3..9]);
    // 括号不成对的表达式不会因为外面套了一层括号反而成立
    let opts = SearchOptions { regex: true, whole_word: true, ..Default::default() };
    assert!(Matcher::new("a)(b", &opts).is_err());
}

#[test]
fn offsets_stay_on_character_boundaries() {
    // `İ` 转小写会变长，`ẞ` 会变短
    assert_eq!(m("foo", false, false, false).find("İ foo ẞ foo"), vec![3..6, 11..14]);
    assert_eq!(m("i", false, false, false).find("İi"), vec![2..3]);
    assert_eq!(m("ß", false, false, false).find("ẞß"), vec![0..3, 3..5]);
    // 纯 ASCII 的查询不命中长得像的符号（开尔文符号、长 s）
    assert_eq!(m("k", false, false, false).find("\u{212a}k"), vec![3..4]);
    assert_eq!(m(".", false, false, true).find("中😀e\u{301}"), vec![0..3, 3..7, 7..8, 8..10]);
    assert_eq!(replace_in_text("a😀b😀", &m("😀", false, false, false), "中").0, "a中b中");
}

#[test]
fn regex_replacement_syntax() {
    let run = |query: &str, text: &str, with: &str| replace_in_text(text, &m(query, false, false, true), with).0;
    assert_eq!(run(r"v(\d)", "v1", "$1_x"), "1_x", "组号后面能紧跟字母和下划线");
    assert_eq!(run(r"v(\d)", "v1", "${1}0 $12 $0"), "10 12 v1");
    assert_eq!(run(r"(?P<y>\d{4})-(?P<m>\d\d)", "2026-12", "$m/${y} $m_"), "12/2026 12_");
    assert_eq!(run("a", "a", "$$1 $$ $"), "$1 $ $");
    // 没有这个组：原样留着；有但没参与匹配：空
    assert_eq!(run("price", "price", "$100 ${x} $name ${"), "$100 ${x} $name ${");
    assert_eq!(run("(a)|(b)", "ab", "[$1$2]"), "[a][b]");
    assert_eq!(run(",", "a,b", r"\n\t\\n\d"), "a\n\t\\n\\db");
    // 普通模式全部原样
    assert_eq!(replace_in_text("a", &m("a", false, false, false), r"$1\n$$").0, r"$1\n$$");
    // 捕获组取决于前后文的
    assert_eq!(run(r"\B(bar)", "foobar bar", "_$1"), "foo_bar bar");
    // 换进去的文字又符合查询时不会再换一遍
    assert_eq!(run("a", "aa", "aa"), "aaaa");
}

#[test]
fn replacing_line_breaks_keeps_the_files_line_ending() {
    let run = |text: &str, query: &str, with: &str| replace_in_text(text, &m(query, false, false, true), with);
    assert_eq!(run("a,b\r\nc,d\r\n", ",", r"\n"), ("a\r\nb\r\nc\r\nd\r\n".into(), 2));
    assert_eq!(run("a,b\n", ",", r"\n").0, "a\nb\n");
    // 删掉换行时 `\r` 一起删；`$` 前面的内容换掉时换行原样
    assert_eq!(run("a\r\nb\nc\r\n", r"\n", " "), ("a b c ".into(), 3));
    assert_eq!(run("a  \r\nb \nc\r\n", " +$", ""), ("a\r\nb\nc\r\n".into(), 2));
    assert_eq!(run("x\r\na\r\nb\r\ny", r"(a)\n(b)", "$2\\n$1").0, "x\r\nb\r\na\r\ny");
}

#[test]
fn selected_text_is_escaped_for_regex_mode() {
    let literal = SearchOptions::default();
    let regex = SearchOptions { regex: true, ..Default::default() };
    assert_eq!(literal.query_for("a(b"), "a(b");
    let query = regex.query_for("a(b");
    assert_eq!(Matcher::new(&query, &regex).unwrap().unwrap().find("x a(b"), vec![2..5]);
}

/// 源码模式的命中由编辑器组件找，其余地方用 `Matcher`：同一个查询必须找到同样的范围
#[test]
fn matches_the_source_editor() {
    use gpui_kit::component::input::Rope;

    let texts = [
        "",
        "foo Foo FOO foobar_foo\nbar\n\nfoo|bar  \n\tend",
        "中文 中文字，猫。小猫 naïve Émile émile\n「引号」😀😀 e\u{301}",
        "İstanbul i ẞ ß K k ſ s",
        "a.b (x) c++ C++ $1 \\n a\\b\n# 标题\n- item\n",
        "aaa aa a\naaaa\n\n\n",
        "one\rtwo\r\nthree\n",
    ];
    let queries = [
        "foo", "foo|bar", "^foo", "foo$", "^", "$", "a*", "a+", r"\b", r"\bfoo\b", ".", ".*", ".+$", r"\n", r"\n\n+", r"\s+",
        r"\s*$", r"\W+", "[^a]+", "中文", "猫", "émile", "É", "i", "İ", "ß", "k", "s", "😀", "(x)", r"\(x\)", "c++", "a.b", "$1",
        "aa", "a a", "(?x)a # c", "a)(b", "(", "[", "a{2}", "(?i)foo", "(?-m)^foo", "(?s)foo.bar", r"\p{Han}+", "|a", "\\", " ",
    ];
    for text in texts {
        for query in queries {
            for bits in 0..8 {
                let opts = SearchOptions { case_sensitive: bits & 1 > 0, whole_word: bits & 2 > 0, regex: bits & 4 > 0 };
                let mut editor = gpui_kit::base::input::SearchMatcher::new();
                editor.set_regex(opts.regex);
                editor.set_whole_word(opts.whole_word);
                editor.update(&Rope::from(text));
                editor.update_query(query, !opts.case_sensitive);
                let ours = Matcher::new(query, &opts);
                assert_eq!(ours.is_err(), editor.is_invalid(), "{query:?} {opts:?}");
                let ours = ours.ok().flatten().map(|m| m.find(text)).unwrap_or_default();
                assert_eq!(ours, *editor.matched_ranges(), "{query:?} in {text:?} {opts:?}");
            }
        }
    }
}
