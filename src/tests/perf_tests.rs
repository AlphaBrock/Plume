//! 高负载文档加载性能基准测试（目录树、首页扫描、顶部百标签多文件加载、超大单文档解析与虚拟化切片）：
//! 运行命令：
//!   cargo test --release perf_benchmark_suite -- --ignored --nocapture

use std::collections::HashMap;
use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::markdown::lang;
use crate::markdown::richtext::{LeafAddr, RichDoc};
use crate::storage::{fileio, home, sidebar};

#[derive(Clone, Copy, Debug, Default)]
struct ProcMetrics {
    working_set_bytes: u64,
    peak_working_set_bytes: u64,
    private_bytes: u64,
    cpu_time_ms: f64,
}

#[cfg(windows)]
fn sample_proc_metrics() -> ProcMetrics {
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    impl FileTime {
        fn as_ms(self) -> f64 {
            let ticks = (u64::from(self.high) << 32) | u64::from(self.low);
            // FILETIME 单位为 100 纳秒
            ticks as f64 / 10_000.0
        }
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(
            process: isize,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn K32GetProcessMemoryInfo(
            process: isize,
            counters: *mut ProcessMemoryCounters,
            cb: u32,
        ) -> i32;
    }

    unsafe {
        let handle = GetCurrentProcess();
        let mut mem = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            ..Default::default()
        };
        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        let _ = K32GetProcessMemoryInfo(handle, &mut mem, mem.cb);
        let _ = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user);
        ProcMetrics {
            working_set_bytes: mem.working_set_size as u64,
            peak_working_set_bytes: mem.peak_working_set_size as u64,
            private_bytes: mem.pagefile_usage as u64,
            cpu_time_ms: kernel.as_ms() + user.as_ms(),
        }
    }
}

#[cfg(not(windows))]
fn sample_proc_metrics() -> ProcMetrics {
    ProcMetrics::default()
}

struct LatencyStats {
    p50: f64,
    p55: f64,
    p90: f64,
    p95: f64,
    p99: f64,
    avg: f64,
    max: f64,
}

fn compute_stats(samples_ms: &mut [f64]) -> LatencyStats {
    samples_ms.sort_by(|a, b| a.total_cmp(b));
    let n = samples_ms.len().max(1);
    let pct = |p: f64| -> f64 {
        let idx = ((n as f64 - 1.0) * p).round() as usize;
        samples_ms[idx.min(n - 1)]
    };
    let avg = samples_ms.iter().sum::<f64>() / n as f64;
    LatencyStats {
        p50: pct(0.50),
        p55: pct(0.55),
        p90: pct(0.90),
        p95: pct(0.95),
        p99: pct(0.99),
        avg,
        max: *samples_ms.last().unwrap_or(&0.0),
    }
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn make_rich_markdown(section_count: usize, seed: usize) -> String {
    let mut out = String::with_capacity(section_count * 720);
    out.push_str(&format!(
        "---\ntitle: \"性能测试文档 #{seed}\"\ntags: [perf, benchmark, plume]\n---\n\n"
    ));
    out.push_str(&format!("# 架构设计与性能测试文档 #{seed}\n\n"));
    out.push_str("[TOC]\n\n");
    for s in 0..section_count {
        out.push_str(&format!("## {}.{s} 模块设计与实现细节\n\n", seed + 1));
        out.push_str("在桌面端 Markdown 编辑器中，**即时渲染**、*行内样式*、`等宽代码` 与 ==高亮文本== 需要在大文档场景下保持毫秒级响应，同时确保 [项目主页](https://github.com/AlphaBrock/Plume) 链接与脚注[^1] 完整往返。\n\n");
        out.push_str(&format!(
            "> [!TIP]\n> 第 {s} 节提示块：虚拟化排版仅渲染视口上下一屏以内的块，避免长文档全量重排。\n\n"
        ));
        out.push_str("- [x] 完成后台异步扫描与解析\n- [ ] 验证多标签页内存与延迟分位数\n  - 嵌套子项说明与增量字数缓存验证\n\n");
        if s % 3 == 0 {
            out.push_str("```rust\npub fn compute_latency(samples: &mut [f64]) -> f64 {\n    samples.sort_by(|a, b| a.total_cmp(b));\n    samples[(samples.len() * 99) / 100]\n}\n```\n\n");
        }
        if s % 4 == 0 {
            out.push_str("| 场景 | P55 | P95 | P99 |\n| :--- | ---: | ---: | ---: |\n| 目录树扫描 | 2.1 ms | 3.4 ms | 4.8 ms |\n| 标签切换 | 1.5 ms | 2.8 ms | 4.1 ms |\n\n");
        }
    }
    out.push_str("[^1]: 性能压测合成文档脚注。\n");
    out
}

fn temp_bench_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("plume-perf-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn populate_workspace_fixture(
    root: &Path,
    folder_count: usize,
    md_files_total: usize,
    ignored_noise_files: usize,
    sections_per_doc: usize,
) -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(folder_count);
    for i in 0..folder_count {
        let sub = match i % 4 {
            0 => root.join(format!("group-{:02}", i / 4)),
            1 => root.join(format!("group-{:02}", i / 4)).join(format!("sub-{i:03}")),
            2 => root
                .join(format!("group-{:02}", i / 4))
                .join(format!("sub-{i:03}"))
                .join("nested"),
            _ => root
                .join(format!("group-{:02}", i / 4))
                .join(format!("sub-{i:03}"))
                .join("nested")
                .join("deep"),
        };
        fs::create_dir_all(&sub).unwrap();
        dirs.push(sub);
    }

    // 模拟真实仓库中的忽略目录与非 Markdown 文件
    let ignored_dir = root.join("node_modules").join("pkg-a");
    fs::create_dir_all(&ignored_dir).unwrap();
    for k in 0..ignored_noise_files.min(300) {
        let _ = fs::write(ignored_dir.join(format!("ignored-{k}.md")), "# ignored\n");
    }
    for k in 0..ignored_noise_files {
        let target_dir = &dirs[k % dirs.len()];
        let _ = fs::write(target_dir.join(format!("asset-{k:04}.png")), b"not-a-md");
    }

    let sample_md = make_rich_markdown(sections_per_doc, 0);
    let mut md_paths = Vec::with_capacity(md_files_total);
    for i in 0..md_files_total {
        let dir = if i < 20 {
            root
        } else {
            &dirs[(i - 20) % dirs.len()]
        };
        let path = dir.join(format!("doc-{i:04}.md"));
        fs::write(&path, &sample_md).unwrap();
        md_paths.push(path);
    }
    md_paths
}

fn print_report(
    name: &str,
    stats: &LatencyStats,
    wall_ms: f64,
    before: ProcMetrics,
    after: ProcMetrics,
    extra: &str,
) {
    let cpu_ms = (after.cpu_time_ms - before.cpu_time_ms).max(0.0);
    let cpu_pct = if wall_ms > 0.001 {
        (cpu_ms / wall_ms) * 100.0
    } else {
        0.0
    };
    let ws_mb = mb(after.working_set_bytes);
    let delta_mb = (after.working_set_bytes as f64 - before.working_set_bytes as f64)
        / (1024.0 * 1024.0);
    let priv_mb = mb(after.private_bytes);
    println!(
        "[PERF] {name}\n  latency(ms): avg={:.2} | p50={:.2} | p55={:.2} | p90={:.2} | p95={:.2} | p99={:.2} | max={:.2}\n  cpu/mem    : cpu_time={:.1}ms ({:.1}% 1-core) | RSS={:.2}MB (delta {:+.2}MB) | Private={:.2}MB | {extra}",
        stats.avg,
        stats.p50,
        stats.p55,
        stats.p90,
        stats.p95,
        stats.p99,
        stats.max,
        cpu_ms,
        cpu_pct,
        ws_mb,
        delta_mb,
        priv_mb,
    );
}

#[test]
#[ignore]
fn perf_benchmark_suite() {
    println!("=== Plume v{} High-Load Performance Benchmark (Release) ===", env!("CARGO_PKG_VERSION"));
    let init_m = sample_proc_metrics();
    println!(
        "[BASE] Initial Process RSS={:.2}MB, Private={:.2}MB\n",
        mb(init_m.working_set_bytes),
        mb(init_m.private_bytes)
    );

    // 1A. 中型工作区目录树扫描（500 篇 md + 50 嵌套目录 + 300 噪声文件）
    {
        let dir = temp_bench_dir("tree-500");
        let _paths = populate_workspace_fixture(&dir, 50, 500, 300, 2);
        // 预热 OS 目录缓存一次后采集 40 轮
        let _ = sidebar::scan_tree_nodes(&dir);
        let before = sample_proc_metrics();
        let wall = Instant::now();
        let mut samples = Vec::with_capacity(40);
        let mut last_entries = 0usize;
        for _ in 0..40 {
            let t0 = Instant::now();
            let nodes = sidebar::scan_tree_nodes(&dir);
            let entries = sidebar::tree_nodes_to_file_entries(&nodes);
            let items = sidebar::tree_nodes_to_items(&nodes);
            last_entries = entries.len();
            black_box((entries, items));
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let wall_ms = wall.elapsed().as_secs_f64() * 1000.0;
        let after = sample_proc_metrics();
        let stats = compute_stats(&mut samples);
        print_report(
            "1A. Directory Tree Scan (500 md / 50 nested dirs + 300 noise)",
            &stats,
            wall_ms,
            before,
            after,
            &format!("entries={last_entries}"),
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // 1B. 重型工作区目录树扫描（3,000 篇 md + 150 嵌套目录 + 1,000 噪声文件）
    {
        let dir = temp_bench_dir("tree-3000");
        let _paths = populate_workspace_fixture(&dir, 150, 3000, 1000, 1);
        let _ = sidebar::scan_tree_nodes(&dir);
        let before = sample_proc_metrics();
        let wall = Instant::now();
        let mut samples = Vec::with_capacity(30);
        let mut last_entries = 0usize;
        for _ in 0..30 {
            let t0 = Instant::now();
            let nodes = sidebar::scan_tree_nodes(&dir);
            let entries = sidebar::tree_nodes_to_file_entries(&nodes);
            let items = sidebar::tree_nodes_to_items(&nodes);
            last_entries = entries.len();
            black_box((entries, items));
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let wall_ms = wall.elapsed().as_secs_f64() * 1000.0;
        let after = sample_proc_metrics();
        let stats = compute_stats(&mut samples);
        print_report(
            "1B. Directory Tree Scan (3,000 md / 150 nested dirs + 1,000 noise)",
            &stats,
            wall_ms,
            before,
            after,
            &format!("entries={last_entries}"),
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // 2. 首页文档总览扫描（200 篇文档摘要提取 + 30 子目录统计 + 12 篇最近打开）
    {
        let dir = temp_bench_dir("home-200");
        let md_body = make_rich_markdown(12, 7);
        let mut recent = Vec::new();
        for i in 0..200 {
            let p = dir.join(format!("note-{i:03}.md"));
            fs::write(&p, &md_body).unwrap();
            if i < 12 {
                recent.push(p.to_string_lossy().into_owned());
            }
        }
        for s in 0..30 {
            let sub = dir.join(format!("folder-{s:02}"));
            fs::create_dir_all(&sub).unwrap();
            for j in 0..5 {
                fs::write(sub.join(format!("sub-{j}.md")), "# Sub\nBody\n").unwrap();
            }
        }
        let _ = home::scan_home(Some(&dir), &recent);
        let before = sample_proc_metrics();
        let wall = Instant::now();
        let mut samples = Vec::with_capacity(30);
        let mut docs_n = 0usize;
        let mut folders_n = 0usize;
        for _ in 0..30 {
            let t0 = Instant::now();
            let snap = home::scan_home(Some(&dir), &recent);
            docs_n = snap.docs.len();
            folders_n = snap.folders.len();
            black_box(snap);
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let wall_ms = wall.elapsed().as_secs_f64() * 1000.0;
        let after = sample_proc_metrics();
        let stats = compute_stats(&mut samples);
        print_report(
            "2. Home Dashboard Scan (200 docs + 30 subdirs + 12 recent)",
            &stats,
            wall_ms,
            before,
            after,
            &format!("docs={docs_n}, folders={folders_n}"),
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // 3. 编辑器顶部加载很多文件（200 个多标签：延迟恢复 vs 全量解析 + 单标签切换 + 磁盘探测）
    {
        let dir = temp_bench_dir("tabs-200");
        let mut tab_paths = Vec::with_capacity(200);
        let mut total_kb = 0usize;
        for i in 0..200 {
            // 混合文档体量（约 6 KB ~ 60 KB）
            let sections = match i % 5 {
                0 => 6,
                1 => 14,
                2 => 24,
                3 => 40,
                _ => 65,
            };
            let content = make_rich_markdown(sections, i);
            total_kb += content.len() / 1024;
            let p = dir.join(format!("tab-{i:03}.md"));
            fs::write(&p, &content).unwrap();
            tab_paths.push(p);
        }

        // 3A-1: 延迟恢复（200 标签中仅解析 1 个活动标签，其余 199 个仅检查路径并延迟占位）
        {
            let before = sample_proc_metrics();
            let wall = Instant::now();
            let mut samples = Vec::with_capacity(30);
            for _ in 0..30 {
                let t0 = Instant::now();
                let mut lazy_placeholders: Vec<Option<PathBuf>> = Vec::with_capacity(200);
                for p in &tab_paths {
                    if p.is_file() {
                        lazy_placeholders.push(Some(p.clone()));
                    }
                }
                let (text, fmt) = fileio::read(&tab_paths[0]).unwrap();
                let mut active = RichDoc::from_markdown(&text, Some(tab_paths[0].clone()));
                active.file_format = fmt;
                let outline = active.outline();
                black_box((lazy_placeholders, active, outline));
                samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            let wall_ms = wall.elapsed().as_secs_f64() * 1000.0;
            let after = sample_proc_metrics();
            let stats = compute_stats(&mut samples);
            print_report(
                "3A-Lazy. Top-Bar 200-Tab Startup Restore (1 active + 199 lazy)",
                &stats,
                wall_ms,
                before,
                after,
                &format!("corpus={}MB across 200 tabs", total_kb / 1024),
            );
        }

        // 3A-2: 全量常驻加载 200 标签（同时把 200 篇文档全部解析驻留内存，测总耗时与单文件分位数 + 内存增量）
        {
            let before = sample_proc_metrics();
            let wall = Instant::now();
            let mut per_file_ms = Vec::with_capacity(200);
            let mut held_docs: Vec<RichDoc> = Vec::with_capacity(200);
            let mut total_blocks = 0usize;
            for p in &tab_paths {
                let t0 = Instant::now();
                let (text, fmt) = fileio::read(p).unwrap();
                let mut doc = RichDoc::from_markdown(&text, Some(p.clone()));
                doc.file_format = fmt;
                let _outline = doc.outline();
                let _nums = doc.display_numbers();
                let mut sc = HashMap::new();
                let _st = doc.stats_with(&mut sc);
                total_blocks += doc.blocks.len();
                held_docs.push(doc);
                per_file_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            let wall_ms = wall.elapsed().as_secs_f64() * 1000.0;
            let after = sample_proc_metrics();
            let stats = compute_stats(&mut per_file_ms);
            print_report(
                "3B. Top-Bar 200-Tab Per-File Open & Full Resident Hold (6KB-60KB mix)",
                &stats,
                wall_ms,
                before,
                after,
                &format!(
                    "total_200_tabs={wall_ms:.1}ms, total_blocks={total_blocks}, corpus={total_kb}KB"
                ),
            );
            black_box(&held_docs);
            drop(held_docs);
        }

        // 3C: 顶部 200 标签后台外部变更元数据探测
        {
            let before = sample_proc_metrics();
            let wall = Instant::now();
            let mut samples = Vec::with_capacity(40);
            for _ in 0..40 {
                let t0 = Instant::now();
                let mut changed = 0usize;
                for p in &tab_paths {
                    if let Ok(m) = fs::metadata(p) {
                        if m.len() > 0 {
                            changed += 1;
                        }
                    }
                }
                black_box(changed);
                samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            let wall_ms = wall.elapsed().as_secs_f64() * 1000.0;
            let after = sample_proc_metrics();
            let stats = compute_stats(&mut samples);
            print_report(
                "3C. 200-Tab External Disk Stamp Probe",
                &stats,
                wall_ms,
                before,
                after,
                "200 stat checks / run",
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    // 4. 超大单文档解析、虚拟化视口切片与增量编辑响应（100 KB / 500 KB / 1 MB）
    for (label, sections) in [
        ("4A. Large Doc ~100KB", 145usize),
        ("4B. Large Doc ~500KB", 720usize),
        ("4C. Mega Doc ~1MB", 1450usize),
    ] {
        let md = make_rich_markdown(sections, 99);
        let size_kb = md.len() as f64 / 1024.0;

        // 4.1 冷解析耗时
        let before = sample_proc_metrics();
        let wall = Instant::now();
        let mut parse_ms = Vec::with_capacity(15);
        let mut doc = RichDoc::from_markdown(&md, None);
        for _ in 0..15 {
            let t0 = Instant::now();
            doc = RichDoc::from_markdown(&md, None);
            black_box(doc.blocks.len());
            parse_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let wall_ms = wall.elapsed().as_secs_f64() * 1000.0;
        let after = sample_proc_metrics();
        let stats = compute_stats(&mut parse_ms);
        print_report(
            &format!("{label} Parse ({size_kb:.0}KB, {} blocks)", doc.blocks.len()),
            &stats,
            wall_ms,
            before,
            after,
            &format!("blocks={}", doc.blocks.len()),
        );

        // 4.2 虚拟化视口渲染窗口切片（假设视口内连续 36 块）+ 单键编辑增量统计
        let total_blocks = doc.blocks.len();
        let mut flags = vec![false; total_blocks];
        let mid = total_blocks / 2;
        for f in flags.iter_mut().skip(mid).take(36) {
            *f = true;
        }
        let mut stats_cache = HashMap::new();
        let _ = doc.stats_with(&mut stats_cache);
        let mut frame_ms = Vec::with_capacity(60);
        let before_f = sample_proc_metrics();
        let wall_f = Instant::now();
        for step in 0..60 {
            let t0 = Instant::now();
            let _ = doc.type_in_leaf(LeafAddr::Block(2), 0..0, "a", false, step > 0);
            let host_blocks = doc.build_editor_host_blocks(&flags);
            let st = doc.stats_with(&mut stats_cache);
            let ol = doc.outline();
            black_box((host_blocks, st, ol));
            frame_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let wall_f_ms = wall_f.elapsed().as_secs_f64() * 1000.0;
        let after_f = sample_proc_metrics();
        let f_stats = compute_stats(&mut frame_ms);
        print_report(
            &format!("{label} Keystroke + Virtual 36-Block Build + Incremental Stats"),
            &f_stats,
            wall_f_ms,
            before_f,
            after_f,
            "60 edits, 36 visible blocks",
        );
    }

    // 5. ``` 围栏 58 语言模糊过滤与原版 SVG 图标光栅化
    {
        let queries = ["", "py", "rs", "ts", "js", "cpp", "dock", "merm", "sh", "sql", "kt", "zig"];
        let before = sample_proc_metrics();
        let wall = Instant::now();
        let mut samples = Vec::with_capacity(600);
        for i in 0..600 {
            let q = queries[i % queries.len()];
            let t0 = Instant::now();
            let res = lang::filter_languages(q);
            black_box(res.len());
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let wall_ms = wall.elapsed().as_secs_f64() * 1000.0;
        let after = sample_proc_metrics();
        let stats = compute_stats(&mut samples);
        print_report(
            "5A. Code Fence 58-Language Fuzzy Filter",
            &stats,
            wall_ms,
            before,
            after,
            "600 queries",
        );

        let before_i = sample_proc_metrics();
        let t_cold = Instant::now();
        let mut ok = 0usize;
        for spec in lang::LANGS {
            if lang::icon_render_image(spec).is_some() {
                ok += 1;
            }
        }
        let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
        let t_warm = Instant::now();
        for spec in lang::LANGS {
            black_box(lang::icon_render_image(spec));
        }
        let warm_ms = t_warm.elapsed().as_secs_f64() * 1000.0;
        let after_i = sample_proc_metrics();
        println!(
            "[PERF] 5B. All {ok} Original Language SVG Icons Rasterize (48x48)\n  cold_all={cold_ms:.2}ms (avg {:.2}ms/icon) | warm_cache_all={warm_ms:.4}ms | RSS={:.2}MB (delta {:+.2}MB)",
            cold_ms / ok.max(1) as f64,
            mb(after_i.working_set_bytes),
            (after_i.working_set_bytes as f64 - before_i.working_set_bytes as f64)
                / (1024.0 * 1024.0),
        );
    }

    let final_m = sample_proc_metrics();
    println!(
        "\n[PEAK] Process PeakWorkingSet={:.2}MB | Final RSS={:.2}MB | Final Private={:.2}MB",
        mb(final_m.peak_working_set_bytes),
        mb(final_m.working_set_bytes),
        mb(final_m.private_bytes)
    );
}
