<p align="center">
  <img src="icon.svg" width="72" alt="Plume">
</p>

<h1 align="center">Plume</h1>

<p align="center">
  <b>A native, GPU-accelerated Markdown desktop editor for Windows.</b><br>
  Built with Rust and GPUI for high-throughput technical writing and document delivery — lossless <code>.md</code> round-trips, dual WYSIWYG/source editing, offline LaTeX &amp; Mermaid, HTML block rendering, and outlined HTML/PDF/Word export.
</p>

<p align="center">
  English · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="https://github.com/AlphaBrock/Plume/releases/latest"><img src="https://img.shields.io/github/v/release/AlphaBrock/Plume?label=release&color=2f6feb" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078d4" alt="Windows 10 and 11">
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-dea584?logo=rust" alt="Built with Rust and GPUI">
  <img src="https://img.shields.io/badge/installer-~14%20MB-2ea043" alt="Installer size about 14 MB">
  <img src="https://img.shields.io/badge/version-v0.5.0-6e7781" alt="Version 0.5.0">
</p>

<p align="center">
  <a href="#download"><b>Download</b></a> ·
  <a href="#features">Features</a> ·
  <a href="#performance">Performance</a> ·
  <a href="#build-from-source">Build</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

> [!NOTE]
> Plume is actively evolving. If you hit a bug or have an idea, please [open an issue](https://github.com/AlphaBrock/Plume/issues).

## Why Plume

**📁 Local-first `.md` with byte-preserving saves.** Zero accounts, zero cloud lock-in, and no proprietary storage layer. Workspaces map directly to folders on disk, and unedited Markdown blocks serialize back byte-for-byte so Git diffs stay clean and reviewable.

**⚡ Native Rust + GPUI rendering pipeline.** Built directly on [GPUI](https://github.com/zed-industries/zed) (`gpui-kit`) with no Electron runtime. Directory scans, Markdown AST parsing, system font warmup, and image/SVG rasterization execute off the UI thread — the edit work for one keystroke in a 1 MB (9,551-block) document takes `0.55 ms` P50 (`0.70 ms` P99), and key-to-screen latency measured end to end is `9.5 ms` P50 (`14.9 ms` P95; the process is fully idle between keys and the CPU drops into a low-power state, see Part 5 of the benchmark report).

**✍️ End-to-end authoring and publishing.** Switch seamlessly between live WYSIWYG and syntax-highlighted source mode (`Ctrl+/`), render offline LaTeX math, Mermaid diagrams, and WYSIWYG HTML blocks inline with pure-Rust engines, and export directly to self-contained HTML, ISO 32000-1 bookmarked PDF, or OOXML Word (`.docx`) with native OMML equations.

## Features

### Write

Headings (H1–H6) with Scroll-Spy outline and live `[TOC]`, nested bullet/ordered/task lists, blockquotes, 5 GFM Alerts plus custom emoji callouts, visual tables (`Ctrl+T`, drag-reorder rows/columns, cell-range copy, multi-column alignment), superscript footnote pills with hover preview and bidirectional sync, and inline formatting (`==highlight==`, `<kbd>`, `<sub>`/`<sup>`, Emoji picker). Every block menu supports inserting above or below. Native Windows IME composition, 100-step undo/redo, Focus Mode (`F8`), and Typewriter Mode (`F9`) are built in.

### Code, Math, Diagrams & HTML

- **58-language code blocks**: Type ```` ``` ```` to search languages with authentic full-color SVG icons and fuzzy aliases; bundled with **JetBrains Mono NL**.
- **Offline LaTeX & Mermaid**: Pure-Rust **[mathra](https://github.com/matheusmota-dev-br/mathra)** math (`$...$` and `$$...$$`, STIX Two Math) and **[mermaid-svg](https://github.com/xmiksay/mermaid)** diagrams (with drag-reorder, templates, and PNG copy) work completely offline, with no browser engine.
- **WYSIWYG HTML blocks, CSS colors & autocomplete**: Renders centered headings, badges, button links, `<picture>` light/dark sources, multi-image strips, multi-block collapsible `<details>`, `<font>`/`<span style>` CSS colors, `<dl>`, `<progress>`, `<meter>`, `<ruby>`, and inline `<svg>` — with automatic `</` closing-tag completion in both WYSIWYG and source modes; complex browser-dependent SVGs (`@font-face`, filters, `<foreignObject>`) rasterize at 2x via an offscreen WebView2 cache.
- **Media library & inline video**: Dragged or pasted images and videos are deduplicated by content hash and archived by date (`~/Pictures/Plume/YYYY/MM/DD/`, `~/Videos/Plume/YYYY/MM/DD/`); `<video>` plays inline.

### Organize in real folders

Switch between multiple local workspaces from the Home dashboard (grid/list views, recent files, instant filter) or open standalone `.md` files directly from Explorer. Multi-tab editing supports drag-reordering, middle-click close, `Ctrl+Shift+T` reopen, lazy startup restoration, `Ctrl+Click` relative local file & `#heading` navigation, instant external disk hot-reload (with one-click conflict reload), and per-file crash recovery snapshots in `%APPDATA%/Plume/`.

### Export with native outlines

- **Standalone HTML**: Single portable file with Base64-inlined images, syntax highlighting, SVG diagrams, and a collapsible Scroll-Spy H1–H6 outline sidebar.
- **A4 PDF**: Headless WebView2 print pipeline plus a pure-Rust ISO 32000-1 `/Outlines` injector that embeds nested H1–H6 bookmarks (UTF-16BE titles, `/PageMode /UseOutlines`, zoom-preserving destinations) readable in Edge, Chrome, Adobe Acrobat, and SumatraPDF.
- **Microsoft Word (`.docx`)**: Pure-Rust OOXML export supporting HTML blocks, tables, multi-level lists, highlighted code blocks, embedded images, and LaTeX-to-OMML native Word equations.

### And more

- **Look & feel**: Light theme and JetBrains-inspired `#191A1C` dark canvas with live Windows 11 MicaAlt backdrop sync (`--no-glass` supported for solid chrome).
- **Live DPI scaling**: Change UI scaling in Settings and apply immediately without restarting, with first-frame viewport anchoring on window resize/maximize.
- **Shortcuts**: Press `Ctrl+Shift+/` or open **Settings -> Shortcuts** for the complete keybinding reference; `Ctrl+P` opens the command palette.
- **Bilingual UI & changelogs**: English and Simplified Chinese interfaces with an in-app multi-version Release Notes viewer.
- **In-app hot updates**: Scheme A atomic binary swap over GitHub Releases with WinHTTP streaming progress, SHA-256 verification, full in-memory multi-tab session handoff, and automatic rollback ([design doc](docs/HOT_UPDATE_DESIGN.md)).

## Roadmap

- [x] Dual-mode WYSIWYG + syntax-highlighted source editor with lossless round-trip save
- [x] GFM tables, alerts, footnotes, `[TOC]`, 58-language code blocks with SVG icons
- [x] Pure-Rust offline math and Mermaid, WYSIWYG HTML blocks, and complex SVG 2x rasterization
- [x] Multi-format export with native outlines: HTML sidebar, PDF `/Outlines`, Word `.docx` (OMML)
- [x] High-load optimizations: lazy tab restore, zero-extra-`stat` tree scan, off-UI-thread I/O
- [x] Windows installer/uninstaller, Explorer integration, single-instance IPC, and Scheme A hot updates
- [x] Uploading image assets to an image hosting service
- [ ] Custom CSS themes and typography presets
- [ ] Incremental/delta hot-update evolution (Scheme C)
- [ ] Cross-platform support (macOS / Linux)

## Download

| Platform | Package | Requirements |
| :--- | :--- | :--- |
| **Windows** (x64 Installer) | [Plume-Setup-0.5.0-x64.exe](https://github.com/AlphaBrock/Plume/releases/latest) | Windows 10 / 11 or Windows Server 2016+ |
| **Windows** (Hot-update Package) | [Plume-*-windows-x64.zip + SHA-256](https://github.com/AlphaBrock/Plume/releases/latest) | Zipped `Plume.exe`, downloaded and unpacked automatically by in-app hot updates |

- Run the installer to set up Plume with optional Explorer context menu (**Open with Plume**) and `.md` file associations; uninstalling never touches your Markdown files.
- If Windows SmartScreen appears on first launch, click **More info -> Run anyway**.
- All releases and SHA-256 checksums are published on [GitHub Releases](https://github.com/AlphaBrock/Plume/releases).

## Performance

End-to-end results from launching the real `Plume.exe` (median of 5 runs, timed from process creation; full method, before/after comparison and remaining issues in [docs/BENCHMARK.md](docs/BENCHMARK.md)):

| Scenario | Documents ready | CPU time to settle | Steady memory (Private) | Peak working set | GPU (dedicated) |
| :--- | ---: | ---: | ---: | ---: | ---: |
| Empty window | **305 ms** | 0.38 s | 67 MB | 69 MB | 33 MB |
| 1 small file (10 KB) | **365 ms** | 0.50 s | 90 MB | 100 MB | 44 MB |
| 1 large file (1 MB) | **496 ms** | 2.08 s | 108 MB | 173 MB | 44 MB |
| 1 very large file (5 MB) | **1.19 s** | 9.84 s | 150 MB | 209 MB | 44 MB |
| 20 small files (20 × 10 KB) | **786 ms** | 0.97 s | 98 MB | 128 MB | 44 MB |
| 10 large files (10 × 1 MB) | **2.13 s** | 5.38 s | 130 MB | 267 MB | 44 MB |

| Operation (in-process, [`src/tests/perf_tests.rs`](src/tests/perf_tests.rs)) | P50 | P99 |
| :--- | ---: | ---: |
| ⌨️ Typing in 1 MB doc (9,551 blocks + 36-block virtual viewport) | **0.55 ms** | 0.70 ms |
| 📄 1 MB document parse (9,551 blocks) | **155 ms** | 162 ms |
| 📑 Cold restore of 200 tabs (lazy: 1 active + 199 placeholders) | **5.86 ms** | 15.34 ms |
| 🌲 Directory scan (3,000 `.md` / 150 dirs + 1,000 noise files) | **13.57 ms** | 14.93 ms |

| | |
| :--- | :--- |
| Windows installer | ~14.3 MB |
| Key to screen | 1 MB document: P50 9.5 ms / P95 14.9 ms at about 12% of one core while typing; no scroll frame over 16.7 ms (measured end to end) |
| Minimized / all tabs closed | Working set trims to 2–20 MB; 10 × 1 MB falls back to 94 MB Private after closing |
| Idle CPU | About 0.04–2.4% of one core, 0.05–1.2% when minimized (180 Hz display; no more per-vsync wakeups when there is nothing to draw, see Part 5 of the benchmark report); no child processes |
| Runtime | Native Rust + GPUI, no Electron |

<sub>Intel Core i5-12600KF (10C/16T) / 31.8 GB RAM / RTX 4070 SUPER, Windows 11 Build 26100, Release build (`Thin LTO`) measured on 2026-12-14 at `b4958c6`; key to screen and idle CPU from the 2026-12-15 rerun. Reproduce with `pwsh -File scripts/benchmark.ps1` and `cargo test --release perf_benchmark_suite -- --ignored --nocapture`.</sub>

## Build from source

Requires the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (`x86_64-pc-windows-msvc`), plus Inno Setup 6/7 if packaging the Windows installer.

```powershell
# Run unit & lossless Markdown round-trip tests
cargo test

# Build Release executable -> target\release\Plume.exe
cargo build --release

# Build Release + Inno Setup installer + SHA-256 -> dist\Plume-Setup-<version>-x64.exe
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-installer.ps1
```

<details>
<summary>CLI flags & project structure</summary>

| Flag | Description |
| :--- | :--- |
| `Plume.exe <file.md> [...]` | Open one or more Markdown files (passing a folder switches workspace) |
| `--new-window` | Launch an independent window bypassing single-instance IPC |
| `--dark` / `--light` | Override theme for this session |
| `--chinese` / `--english` | Override UI language for this session |
| `--no-glass` | Disable Windows 11 MicaAlt backdrop |
| `--register-integration` / `--unregister-integration` | Register or remove Explorer context menu and `.md` associations |

```text
Plume/
├── src/
│   ├── main.rs            # Entrypoint, shell globals, window creation, single-instance IPC
│   ├── markdown/          # Block/inline parser, HTML AST, RichDoc model, syntax highlighting, Emoji
│   ├── export/            # Standalone HTML, WebView2 PDF + ISO 32000-1 outlines, OOXML .docx
│   ├── media/             # Async image/SVG cache, native Mermaid & math engines, SVG WebView2 worker, inline video
│   ├── storage/           # Prefs, date-archived media library, crash recovery, file I/O, fs watcher
│   ├── ui/                # Theme/MicaAlt, typography, animations, i18n, SVG icons, WYSIWYG canvas
│   ├── platform/          # Win32 DPI/backdrop, WinHTTP, clipboard, shell integration, hot-update engine
│   ├── workspace/         # App shell (chrome / editing / editor_view / home_view / ops / overlays / tabs)
│   └── tests/             # Editing, lossless Markdown round-trip, and Release perf benchmarks
├── locales/               # Embedded UI strings (en_US.json / zh_CN.json)
├── assets/                # JetBrains Mono NL, 58 language SVG icons
├── docs/                  # Architecture notes (HOT_UPDATE_DESIGN.md)
├── installer/             # Inno Setup script & localization
├── scripts/               # Release & installer packaging script
└── vendor/                # Patched gpui-pre-windows (WinServer 2016 compatibility + live UI scaling)
```

</details>

## Recent updates

- **0.5.0** (Dec 13): Built-in pure-Rust Excalidraw whiteboard and persistent Scratch Whiteboard, adaptive full-screen Slides presentation mode (`F5`) with live pen/laser/eraser annotations and collapsible pill toolbar, immersive Focus Mode (`F11`) and three-step Page Width (Standard/Wide/Full), global Apple-style GPU subpixel spring motion with 180 Hz frame pacing and FLIP Home card grid reflow, redesigned inline video/audio cards with seamless anti-aliased WebView2 playback, refined syntax highlight palette with native Mermaid highlighting, categorized editor More menu, independent cascading submenus, and MIT license.
- **0.4.4** (Dec 9): Crisp Mermaid diagrams with a zoomable, pannable canvas and native text labels, an immersive full-screen image viewer, regrouped and trimmed Settings pages, a floating image toolbar in tables, and GFM double-tilde-only strikethrough so `~1 ms` or `20~60` no longer get struck through.
- **0.4.3** (Dec 8): PicGo image upload and Image settings page, expanded editor settings with proportional `Ctrl+Wheel`/pinch zoom, Source-mode caret/scroll sync and unified Find panel, nested code blocks in list items, large-document fixes (linear-time vendored markdown-rs, chunked parsing, virtualized `[TOC]`, off-UI-thread source typing) cutting the 5 MB parse peak from 1.44 GB to 64 MB, and update checks that avoid GitHub API 403 rate limits.
- **0.4.2** (Dec 6): Pure-Rust offline `mermaid-svg` and `mathra` engines with ~120x faster Mermaid rendering (`memmap-fonts`), overhauled image loading UX and native lightbox viewer, Typora-style list/sub-content editing, deep GPU/heap memory reclamation and 6s releasable `syntect`, crash-recovery tracking across rename/delete/hot-update, inline Settings Release Notes sub-view, and `vX.Y.Z` GitHub Actions release automation.
- **0.4.1** (Dec 4): Full HTML block & inline CSS color coverage (`<font>`, `<span style>`, `<dl>`, `<progress>`, `<meter>`, `<ruby>`, inline `<svg>`), `</` HTML closing-tag autocomplete in WYSIWYG and source modes, multi-block `<details>` collapsing, instant external hot-reload with conflict Reload button, unified relative file & `#heading` links, wrapping `<sub>` captions, reduced sidebar/drawer toggle flicker, refactored Release Notes modal, and UTF-8 slicing safety fixes.
- **0.4.0** (Dec 4): WYSIWYG HTML block rendering, WebView2 2x complex SVG rasterizer, native H1–H6 outlines for HTML & PDF exports, full HTML block Word `.docx` export, Scheme A in-app hot updates, 58-language authentic SVG fence icons, `#191A1C` dark canvas + MicaAlt fix, live DPI scaling, viewport resize anchoring, off-UI-thread scroll/load optimizations, upgraded footnotes, insert above/below block menus, and bilingual multi-version changelog viewer.
- **0.3.1** (Dec 4): Initial standalone Plume desktop release with dual-mode WYSIWYG/Source editing, tables, offline MathJax & Mermaid, multi-workspace Home view, date-archived media library, HTML/PDF/Word export, and Windows shell integration.

Full notes for every version are in [CHANGELOG.md](CHANGELOG.md) and [GitHub Releases](https://github.com/AlphaBrock/Plume/releases).

## Acknowledgments & Third-Party Notices

Plume builds on and takes inspiration from:

- **[quiet-md](https://github.com/s1dashu/quiet-md)** — calm minimalist design philosophy, Home card layout, settings structure, block drag feel, and export aesthetics.
- **[GPUI](https://github.com/zed-industries/zed)** & **[gpui-kit](https://github.com/longbridge/gpui-kit)** — GPU-accelerated native desktop UI framework and component library.
- **[mermaid-svg](https://github.com/xmiksay/mermaid)**, **[mathra](https://github.com/matheusmota-dev-br/mathra)** & **[STIX Two](https://github.com/stipub/stixfonts)**, **[JetBrains Mono](https://github.com/JetBrains/JetBrainsMono)**, **[Devicon](https://github.com/devicons/devicon)**, **[Material Icon Theme](https://github.com/PKief/vscode-material-icon-theme)**, **[markdown-rs](https://github.com/wooorm/markdown-rs)**, **[resvg](https://github.com/linebender/resvg)**, and **[syntect](https://github.com/trishume/syntect)**.

Complete third-party license notices are listed in [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt).

## Star History

<a href="https://www.star-history.com/#AlphaBrock/Plume&type=date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=AlphaBrock/Plume&type=date&theme=dark" />
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=AlphaBrock/Plume&type=date" />
  </picture>
</a>
