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
  <img src="https://img.shields.io/badge/version-v0.4.2-6e7781" alt="Version 0.4.2">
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

**⚡ Native Rust + GPUI rendering pipeline.** Built directly on [GPUI](https://github.com/zed-industries/zed) (`gpui-kit`) with no Electron runtime. Directory scans, Markdown AST parsing, system font warmup, and image/SVG rasterization execute off the UI thread — typing in a 1 MB (9,551-block) document measures `0.67 ms` P50 (`1.33 ms` P99), leaving ample headroom inside a 120 Hz `8.33 ms` frame budget.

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
- [ ] Uploading image assets to an image hosting service
- [ ] Custom CSS themes and typography presets
- [ ] Incremental/delta hot-update evolution (Scheme C)
- [ ] Cross-platform support (macOS / Linux)

## Download

| Platform | Package | Requirements |
| :--- | :--- | :--- |
| **Windows** (x64 Installer) | [Plume-Setup-0.4.2-x64.exe](https://github.com/AlphaBrock/Plume/releases/latest) | Windows 10 / 11 or Windows Server 2016+ |
| **Windows** (Hot-update Binary) | [Plume.exe + SHA-256](https://github.com/AlphaBrock/Plume/releases/latest) | Used automatically by in-app hot updates |

- Run the installer to set up Plume with optional Explorer context menu (**Open with Plume**) and `.md` file associations; uninstalling never touches your Markdown files.
- If Windows SmartScreen appears on first launch, click **More info -> Run anyway**.
- All releases and SHA-256 checksums are published on [GitHub Releases](https://github.com/AlphaBrock/Plume/releases).

## Performance

Measured with the built-in Release benchmark suite ([`src/tests/perf_tests.rs`](src/tests/perf_tests.rs)):

| Operation | P50 | P95 | P99 |
| :--- | ---: | ---: | ---: |
| ⌨️ Typing in 1 MB doc (9,551 blocks + 36-block virtual viewport) | **0.67 ms** | 1.16 ms | 1.33 ms |
| 📑 Cold restore of 200 tabs (lazy: 1 active + 199 placeholders) | **7.64 ms** | 12.25 ms | 14.94 ms |
| 🌲 Directory scan (3,000 `.md` / 150 dirs + 1,000 noise files) | **14.91 ms** | 17.44 ms | 20.16 ms |
| 🔍 200-tab external change probe (`stat`) | **5.85 ms** | 7.71 ms | 8.65 ms |

| | |
| :--- | :--- |
| Windows installer | ~14.3 MB |
| Baseline RSS | ~9.0 MB (Private ~3.6 MB) |
| Runtime | Native Rust + GPUI, no Electron |

<sub>Intel Core i5-12600KF (10C/16T) / 31.8 GB RAM, Windows 11 Build 26100, Release build (`Thin LTO`). Reproduce with `cargo test --release perf_benchmark_suite -- --ignored --nocapture`.</sub>

<details>
<summary>Full benchmark results (13 scenarios)</summary>

| Scenario | Avg | P50 | P95 | P99 | Memory (RSS / Delta) |
| :--- | ---: | ---: | ---: | ---: | :--- |
| Directory tree scan (500 md / 50 dirs + 300 noise) | 4.77 ms | 4.66 ms | 5.39 ms | 6.53 ms | 10.55 MB (+1.12 MB) |
| Directory tree scan (3,000 md / 150 dirs + 1,000 noise) | 15.40 ms | 14.91 ms | 17.44 ms | 20.16 ms | 13.10 MB (+1.97 MB) |
| Home dashboard scan (200 summaries / 30 dirs / 12 recent) | 17.73 ms | 17.51 ms | 25.53 ms | 25.96 ms | 11.79 MB (< 2 MB) |
| 200-tab cold restore (lazy: 1 active + 199 placeholders) | 8.00 ms | 7.64 ms | 12.25 ms | 14.94 ms | 13.28 MB (+1.44 MB) |
| 200-tab eager parse (6–60 KB mixed, 40,160 blocks) | 9.52 ms/doc | 7.22 ms | 21.37 ms | 23.67 ms | 110.32 MB (+97.04 MB) |
| 200-tab external change probe (200 `stat` calls) | 6.04 ms | 5.85 ms | 7.71 ms | 8.65 ms | +0.00 MB |
| 100 KB document parse (960 blocks) | 22.39 ms | 22.31 ms | 24.21 ms | 24.62 ms | 48.81 MB |
| 100 KB single-key edit + virtual viewport (36 blocks) | 0.07 ms | 0.07 ms | 0.08 ms | 0.08 ms | +0.24 MB |
| 500 KB document parse (4,744 blocks) | 156.39 ms | 157.73 ms | 171.07 ms | 171.54 ms | 114.32 MB |
| 500 KB single-key edit + virtual viewport (36 blocks) | 0.27 ms | 0.25 ms | 0.32 ms | 0.38 ms | +0.07 MB |
| 1 MB document parse (9,551 blocks) | 386.97 ms | 384.54 ms | 400.96 ms | 413.39 ms | 159.29 MB |
| 1 MB single-key edit + virtual viewport (36 blocks) | 0.71 ms | 0.67 ms | 1.16 ms | 1.33 ms | +1.93 MB |
| ```` ``` ```` 58-language fuzzy filter & SVG rasterization | < 0.01 ms | < 0.01 ms | < 0.01 ms | 0.01 ms | +1.41 MB (texture cache) |

</details>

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
