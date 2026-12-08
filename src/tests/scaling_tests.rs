//! 大文档打开路径的复杂度回归测试。
//!
//! 之前几次「打开大文档卡死」都是某一步不知不觉变成了 O(n²)：脚注多的文档解析、脚注引用索引、
//! 首帧给每个叶子建行内视图、未闭合代码围栏下的分段解析。这里每项都在 N 和 4N 两个规模下计时，
//! 只断言耗时比例（线性约 4 倍，平方约 16 倍），不卡绝对毫秒数，CI 机器快慢都不影响。
//!
//! 默认忽略，单独跑：`cargo test --release -- --ignored scaling_ --test-threads=1`

use std::time::{Duration, Instant};

use crate::markdown::richtext::RichDoc;

/// N → 4N 允许的最大耗时倍数：线性约 4，留足噪声余量；平方增长会到 16 左右。
pub(crate) const MAX_RATIO: f64 = 9.0;

/// 取 `runs` 次里最快的一次，压掉调度抖动。
pub(crate) fn best_of(runs: usize, mut f: impl FnMut()) -> Duration {
    (0..runs)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .min()
        .unwrap_or_default()
}

/// 断言 `large`（4 倍规模）相对 `small` 的耗时比例没有超过 [`MAX_RATIO`]。
pub(crate) fn assert_scales_linearly(what: &str, small: Duration, large: Duration) {
    // 小规模太快时比例全是噪声：给分母一个下限
    let base = small.max(Duration::from_micros(500)).as_secs_f64();
    let ratio = large.as_secs_f64() / base;
    eprintln!("{what}: N={small:?} 4N={large:?} ratio={ratio:.1}");
    assert!(
        ratio < MAX_RATIO,
        "{what} grows super-linearly: N took {small:?}, 4N took {large:?} (x{ratio:.1})"
    );
}

/// 一份「什么都有一点」且脚注很多的文档：标题、带粗体/链接/脚注引用的段落、表格、代码块，结尾是全部脚注定义。
fn footnote_heavy_markdown(sections: usize) -> String {
    let mut md = String::with_capacity(sections * 260);
    md.push_str("# Scaling fixture\n\n");
    for i in 0..sections {
        md.push_str(&format!(
            "## Section {i}\n\nParagraph {i} with **bold**, a [link](https://example.com/{i}) and notes[^n{i}] [^n{j}].\n\n",
            j = i / 2
        ));
        if i % 10 == 0 {
            md.push_str(&format!("| a{i} | b[^n{i}] |\n| --- | --- |\n| 1 | 2 |\n\n"));
        }
        if i % 25 == 0 {
            md.push_str(&format!("```rust\nfn f{i}() {{}}\n```\n\n"));
        }
    }
    for i in 0..sections {
        md.push_str(&format!("[^n{i}]: Footnote {i} text, see [^n{j}].\n", j = i / 3));
    }
    md
}

const SMALL: usize = 1_000;
const LARGE: usize = SMALL * 4;

#[test]
#[ignore]
fn scaling_parse_footnote_heavy_document() {
    let small = footnote_heavy_markdown(SMALL);
    let large = footnote_heavy_markdown(LARGE);
    let t_small = best_of(3, || drop(RichDoc::from_markdown(&small, None)));
    let t_large = best_of(3, || drop(RichDoc::from_markdown(&large, None)));
    assert_scales_linearly("parse footnote-heavy doc", t_small, t_large);
}

#[test]
#[ignore]
fn scaling_footnote_ref_index() {
    let small = RichDoc::from_markdown(&footnote_heavy_markdown(SMALL), None);
    let large = RichDoc::from_markdown(&footnote_heavy_markdown(LARGE), None);
    let t_small = best_of(5, || drop(small.footnote_ref_index()));
    let t_large = best_of(5, || drop(large.footnote_ref_index()));
    assert_scales_linearly("footnote_ref_index", t_small, t_large);
}

#[test]
#[ignore]
fn scaling_first_frame_inline_views() {
    // 首帧要给可见叶子建行内视图；这里一次建全篇，任何按叶子扫全文的写法都会露馅
    let build_all = |md: &str| {
        let doc = RichDoc::from_markdown(md, None);
        let leaves = doc.ordered_leaves();
        let t = Instant::now();
        let mut chars = 0usize;
        for (_, addr) in &leaves {
            if let Some(rt) = doc.leaf_rich_text(*addr) {
                chars += rt.rendered_text().len();
            }
        }
        assert!(chars > 0);
        t.elapsed()
    };
    let small = footnote_heavy_markdown(SMALL);
    let large = footnote_heavy_markdown(LARGE);
    let t_small = (0..3).map(|_| build_all(&small)).min().unwrap();
    let t_large = (0..3).map(|_| build_all(&large)).min().unwrap();
    assert_scales_linearly("inline views for every leaf", t_small, t_large);
}

#[test]
#[ignore]
fn scaling_parse_with_unclosed_fence() {
    // 开头一个永不闭合的代码围栏：分段解析每段都要回退重试，回退策略不对就会变成平方
    let doc = |sections: usize| {
        let mut md = String::from("```\nnever closed\n\n");
        for i in 0..sections {
            md.push_str(&format!("# heading {i}\n\nbody {i}\n\n"));
        }
        md
    };
    // 两个规模都要明显超过 256KB 的分段阈值（约 560KB / 2.3MB），否则比的是两条不同路径
    let small = doc(20_000);
    let large = doc(80_000);
    let t_small = best_of(3, || drop(RichDoc::from_markdown(&small, None)));
    let t_large = best_of(3, || drop(RichDoc::from_markdown(&large, None)));
    assert_scales_linearly("parse with unclosed fence", t_small, t_large);
}


#[test]
#[ignore]
fn scaling_parse_table_heavy_document() {
    // GFM 表格会在 markdown-rs 里产生大量 EditMap 改动，那里线性查找曾让 5MB 表格文档解析 113s
    let doc = |rows: usize| {
        let mut md = String::from("| id | name | note | value |\n| --- | :--- | :---: | ---: |\n");
        for i in 0..rows {
            md.push_str(&format!("| {i} | **row {i}** | `code {i}` and [l](u{i}) | {} |\n", i * 7));
        }
        md
    };
    let small = doc(3_000);
    let large = doc(12_000);
    let t_small = best_of(3, || drop(RichDoc::from_markdown(&small, None)));
    let t_large = best_of(3, || drop(RichDoc::from_markdown(&large, None)));
    assert_scales_linearly("parse table-heavy doc", t_small, t_large);
}
