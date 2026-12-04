# Plume

**English** · [简体中文](README.zh-CN.md) · [Changelog](CHANGELOG.md)

A local-first, GPU-accelerated WYSIWYG Markdown desktop editor for Windows, written in Rust with [GPUI](https://github.com/zed-industries/zed) (`gpui-kit`).

- **Version**: `v0.4.0`
- **Target**: Windows 10 / 11 & Windows Server 2016+ (`x86_64-pc-windows-msvc`; Win11 22H2+ MicaAlt backdrop)
- **Storage**: Plain `.md` files on disk with byte-preserving round-trip serialization

---

## Technical Highlights

- **Dual-Mode Editor (`WYSIWYG` / `Source`)**: Live inline Markdown rendering with syntax-highlighted source toggle (`Ctrl+/`), native Windows IME composition, lossless round-trip serialization, and 100-step undo/redo.
- **GFM, HTML & Rich Blocks**: H1–H6 headings with Scroll-Spy outline and live `[TOC]`, nested lists/tasks, 5 GFM Alerts + custom emoji callouts, visual tables (`Ctrl+T`, drag-reorder, cell-range copy), superscript footnote pills with hover preview and bidirectional sync, and WYSIWYG HTML blocks (`<details>`, centered headers, badges, `<picture>`, multi-image strips).
- **Code, Math, Diagrams & Media**: 58-language syntax highlighting with authentic full-color SVG fence icons (```` ``` ````) and bundled JetBrains Mono NL; offline MathJax 3 (`$...$` / `$$...$$`); offline Mermaid v11 (with pure-Rust `mermaid-svg` fallback); offscreen WebView2 2x rasterization for complex SVGs (`@font-face`, filters, `<foreignObject>`); date-organized deduplicated media library (`~/Pictures/Plume`, `~/Videos/Plume`) and inline `<video>` playback.
- **Multi-Format Export with Native Outlines**:
  - **HTML**: Single-file output with inlined Base64 assets, syntax highlighting, SVG diagrams, and a collapsible Scroll-Spy H1–H6 sidebar.
  - **PDF**: Headless WebView2 A4 print pipeline + pure-Rust ISO 32000-1 `/Outlines` injector (nested H1–H6 bookmarks, UTF-16BE titles, `/PageMode /UseOutlines`).
  - **Word (`.docx`)**: Pure-Rust OOXML generator supporting HTML blocks, tables, lists, code highlighting, embedded images, and LaTeX-to-OMML native Word equations.
- **Workspace, Performance & Windows Integration**: Multi-workspace Home view, lazy-restored tabs, `#191A1C` dark canvas with live MicaAlt sync, restart-free DPI scaling, per-file crash recovery (`%APPDATA%/Plume/`), Inno Setup installer, Explorer context menu / `.md` associations, single-instance IPC, and Scheme A atomic hot-updates via GitHub Releases ([design doc](docs/HOT_UPDATE_DESIGN.md)).

---

## Performance Benchmarks

Reproducible Release benchmark suite in [`src/tests/perf_tests.rs`](src/tests/perf_tests.rs):

- **Machine**: Intel Core i5-12600KF (10C/16T) · 31.8 GB RAM · Windows 11 (Build 26100)
- **Build**: `cargo test --release` (Thin LTO; baseline RSS `9.01 MB` / Private `3.59 MB`)

```powershell
cargo test --release perf_benchmark_suite -- --ignored --nocapture
```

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

**Why it stays responsive under load**:

- **Lazy tab restore**: Only the active tab is parsed at startup (`~238x` faster, `~67x` less memory than eager restore of 200 tabs); inactive tabs parse on demand.
- **Off-UI-thread I/O & rasterization**: Directory scans, AST parsing, disk sync, system font warmup, image decoding, and `resvg`/WebView2 rasterization all run on background workers.
- **Zero-extra-`stat` tree scan**: Reuses Windows `FindNextFileW` metadata via `DirEntry::file_type()` with root-priority entry quotas (up to 5,000 entries).
- **Viewport virtualization & revision caching**: Only ~36 visible/buffered blocks mount per frame; outline, numbering, and word counts cache by `(tab_id, revision)` (`1.33 ms` P99 keystroke on a 1 MB file).

---

## Build & Packaging

### Prerequisites

- **Rust**: Pinned automatically via [`rust-toolchain.toml`](rust-toolchain.toml) (`x86_64-pc-windows-msvc`)
- **Inno Setup 6 / 7**: Required only for building the Windows installer

### Commands

```powershell
# Run unit & round-trip test suite
cargo test

# Build optimized Release binary -> target\release\Plume.exe
cargo build --release

# Build Release binary + Inno Setup installer + SHA-256 -> dist\Plume-Setup-<version>-x64.exe
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-installer.ps1
```

### CLI Flags

| Flag | Description |
| :--- | :--- |
| `Plume.exe <file.md> [...]` | Open one or more Markdown files (passing a folder switches workspace) |
| `--new-window` | Launch a separate window bypassing single-instance IPC |
| `--dark` / `--light` | Override theme for the session |
| `--chinese` / `--english` | Override UI locale for the session |
| `--no-glass` | Disable Win11 MicaAlt backdrop |
| `--register-integration` / `--unregister-integration` | Register or remove Explorer context menu and `.md` file associations |
| `--register-context-menu` / `--unregister-context-menu` | Toggle Explorer context menu only |
| `--register-file-assoc` / `--unregister-file-assoc` | Toggle `.md` file associations only |

---

## Project Structure

```text
Plume/
├── src/
│   ├── main.rs            # Entrypoint, shell globals, window creation, single-instance IPC
│   ├── markdown/          # Block/inline parser, HTML AST, RichDoc model, syntax highlighting, Emoji
│   ├── export/            # Standalone HTML, headless WebView2 PDF + ISO 32000-1 outlines, OOXML .docx
│   ├── media/             # Async image/SVG cache, Mermaid/MathJax/SVG WebView2 worker, inline video
│   ├── storage/           # Prefs, date-archived media library, crash recovery, file I/O, fs watcher
│   ├── ui/                # Theme/MicaAlt, typography, animations, i18n, SVG icons, WYSIWYG canvas
│   ├── platform/          # Win32 DPI/backdrop, WinHTTP, clipboard, shell integration, hot-update engine
│   ├── workspace/         # App shell (chrome / editing / editor_view / home_view / ops / overlays / tabs)
│   └── tests/             # Editing, lossless Markdown round-trip, and Release perf benchmarks
├── locales/               # Embedded UI strings (en_US.json / zh_CN.json)
├── assets/                # Bundled JetBrains Mono NL, 58 language SVG icons, offline Mermaid & MathJax
├── docs/                  # Architecture notes (HOT_UPDATE_DESIGN.md)
├── installer/             # Inno Setup script and localization
├── scripts/               # Release & installer packaging script
└── vendor/                # Patched gpui-pre-windows (WinServer 2016 compatibility + live UI scaling)
```

---

## Essential Keybindings

Press `Ctrl+Shift+/` or open **Settings -> Shortcuts** for the full binding table.

| Action | Shortcut |
| :--- | :--- |
| Slash insert menu / Code fence picker | `/` / ```` ``` ```` at line start |
| Command palette / Settings / Shortcuts | `Ctrl+P` / `Ctrl+,` / `Ctrl+Shift+/` |
| Toggle WYSIWYG & Source mode | `Ctrl+/` |
| New / Open / Save | `Ctrl+N` / `Ctrl+O` / `Ctrl+S` |
| Close / Cycle / Reopen tab | `Ctrl+W` / `Ctrl+Tab` / `Ctrl+Shift+T` |
| Sidebar / Focus file tree | `Ctrl+\` / `Ctrl+Shift+E` |
| Find / Replace / Insert table | `Ctrl+F` / `Ctrl+H` / `Ctrl+T` |
| Bold / Italic / Code / Link | `Ctrl+B` / `Ctrl+I` / ``Ctrl+` `` / `Ctrl+K` |
| Focus / Typewriter mode | `F8` / `F9` |
| Move block up / down | `Alt+Up` / `Alt+Down` |

---

## Acknowledgments

Plume draws inspiration and core building blocks from:

- **[quiet-md](https://github.com/s1dashu/quiet-md)** — minimalist UI philosophy, Home card layout, settings structure, block drag feel, and export aesthetics.
- **[GPUI](https://github.com/zed-industries/zed)** & **[gpui-kit](https://github.com/longbridge/gpui-kit)** — GPU-accelerated native desktop UI framework and component kit.
- **[Mermaid](https://github.com/mermaid-js/mermaid)**, **[MathJax](https://github.com/mathjax/MathJax)**, **[JetBrains Mono](https://github.com/JetBrains/JetBrainsMono)**, **[Devicon](https://github.com/devicons/devicon)**, **[Material Icon Theme](https://github.com/PKief/vscode-material-icon-theme)**, **[markdown-rs](https://github.com/wooorm/markdown-rs)**, **[resvg](https://github.com/linebender/resvg)**, and **[syntect](https://github.com/trishume/syntect)**.

See [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt) for full third-party license notices.
