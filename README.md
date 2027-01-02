<p align="center">
  <img src="icon.svg" width="72" alt="Plume">
</p>

<h1 align="center">Plume</h1>

<p align="center">
  <b>A fast, native Markdown editor for Windows.</b><br>
  Written in Rust and drawn on the GPU with GPUI. Your notes stay plain <code>.md</code> files on disk.
</p>

<p align="center">
  English · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="https://github.com/AlphaBrock/Plume/releases/latest"><img src="https://img.shields.io/github/v/release/AlphaBrock/Plume?label=release&color=2f6feb" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078d4" alt="Windows 10 and 11">
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-dea584?logo=rust" alt="Built with Rust and GPUI">
  <img src="https://img.shields.io/badge/installer-~18%20MB-2ea043" alt="Installer size about 18 MB">
  <img src="https://img.shields.io/badge/license-MIT-6e7781" alt="MIT license">
</p>

<p align="center">
  <a href="#download"><b>Download</b></a> ·
  <a href="#features">Features</a> ·
  <a href="#performance">Performance</a> ·
  <a href="#build-from-source">Build</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

<p align="center">
  <img src="assets/posters/hero-bento.en.png" alt="The Plume editor with a file tree and a document that holds a hand-drawn whiteboard, a formula and code; below it, the built-in whiteboard and a Mermaid mind map" width="100%">
</p>

## Why Plume

- **Plain files.** A workspace is a folder on disk. There is no account, no cloud and no database, and blocks you didn't edit are saved back byte for byte, so Git diffs stay clean.
- **Fast and light.** No Electron and no bundled browser. An empty window is ready in about 0.3 s with 67 MB of memory, and an idle window uses almost no CPU. See [Performance](#performance).
- **Everything works offline.** Math, Mermaid diagrams, the whiteboard, slides and HTML/PDF/Word export all run locally.

## Features

### Writing

- **WYSIWYG and source mode.** Switch with `Ctrl+/`. The caret and scroll position carry over in both directions, and the target line flashes briefly so you can find it.
- **Markdown coverage.** GFM tables (`Ctrl+T`, drag rows and columns), task lists, GFM alerts, footnotes with hover preview, `[TOC]`, `==highlight==`, `<kbd>`, `<sub>`/`<sup>` and emoji.
- **HTML blocks.** Centered headings, badges, `<details>`, `<picture>`, CSS colors and inline `<svg>` render in place. Typing `</` closes the nearest open tag.
- **Focus tools.** Focus mode (`F11`), paragraph focus (`F8`), typewriter mode (`F9`), three page widths (standard, wide, full) and editor zoom (`Ctrl+Wheel` or pinch).
- **Paste from web pages and Word** as Markdown, with images filed for you. `Ctrl+Shift+V` pastes plain text.
- **Command palette** (`Ctrl+P`) and a searchable shortcut reference (`Ctrl+Shift+/`).

### Code, math and diagrams

- **Code blocks in 60 languages.** Type ```` ``` ```` to pick a language. Highlighting uses one palette in the editor, source mode and exports.
- **Math.** `$...$` and `$$...$$` are typeset by [mathra](https://github.com/matheusmota-dev-br/mathra) with STIX Two Math, including `\ce{}` chemistry.
- **Mermaid.** Diagrams are drawn natively with crisp text. Zoom and pan inside the card, or open one full screen.

<p align="center">
  <img src="assets/screenshots/editor-dark.en.png" alt="Dark theme with a highlighted Rust code block and a Mermaid sequence diagram" width="100%">
</p>

### Whiteboard and slides

- **Whiteboard.** Insert a hand-drawn whiteboard into any document (`Ctrl+Shift+D`), or open the Scratch Whiteboard (`Ctrl+Shift+B`), which saves itself. It has shapes, elbow arrows, freehand, text, images, sticky notes, comments and search. Boards are stored as standard `.excalidraw.svg` files and export to SVG, PNG and `.excalidraw`.
- **Slides.** Press `F5` to present the current document. Headings and `---` split the slides, layouts fit common screen ratios without black bars, and you can draw with a pen (`P`), laser pointer (`K`) or eraser (`E`).

<p align="center">
  <img src="assets/screenshots/whiteboard.en.png" alt="Built-in whiteboard with shapes, arrows, sticky notes and freehand strokes" width="100%">
</p>

<p align="center">
  <img src="assets/posters/slides.en.png" alt="Presenting with F5: a flowchart and data table circled with the pen, plus math, whiteboard and picture slides" width="100%">
</p>

### Working with AI (preview)

- **Connect AI tools.** Plume has a built-in MCP server. Connect Claude Code, Codex, Claude Desktop or Antigravity in one click under Settings → AI Tools, and they can search, read and edit the documents in your workspaces. It is off by default.
- **Review every edit.** AI changes are marked in red and green in the text. Step through them, then keep or undo each one.
- **AI panel.** A panel on the right shows progress, the files to review and a timeline of every step. Deleting and other operations you choose wait for your approval.

<p align="center">
  <img src="assets/posters/ai-review.en.png" alt="Reviewing AI edits: the file tree on the left, changes marked in red and green in the middle, and progress, files to review and a timeline on the right" width="100%">
</p>

### Images and media

- **Paste or drag** images and videos. Plume deduplicates them and files them by date under `~/Pictures/Plume/` and `~/Videos/Plume/`.
- **Upload to an image host** through [PicGo](https://github.com/Molunerfinn/PicGo). A local placeholder shows until the upload finishes.
- **Image viewer** with zoom, pan and full screen (`F` / `F11`). `<video>` and `<audio>` play inline.

### Files and notes

- **Workspaces and Home.** Switch between folders, browse recent files, or open a single `.md` from Explorer.
- **Tabs.** Drag to reorder, middle-click to close, `Ctrl+Shift+T` to reopen. Many tabs restore lazily at startup.
- **Workspace search and replace.** `Ctrl+Shift+F` searches every Markdown file in the workspace, with match case, whole word and regex.
- **Wiki links.** Link documents with `[[file]]` or `[[file#heading]]`. Backlinks are listed under the outline, and links can be updated when you rename a file.
- **Version history.** Every save keeps a version you can compare and restore. Workspaces synced with Git also show the document at every commit, plus the commit log.
- **Sync.** Sync a workspace with your own Git repository, S3 object storage or WebDAV when you click. Conflict copies left by Syncthing, Dropbox, Nextcloud and others can be merged change by change.
- **Safe editing.** Files changed on disk reload at once, and every document has crash-recovery snapshots in `%APPDATA%/Plume/`.

### Export

- **HTML.** A single file with inlined images and a collapsible outline.
- **PDF.** A4, with an H1–H6 bookmark tree.
- **Word (`.docx`).** Tables, lists, highlighted code, images and native Word equations.

### Windows integration

- **Installer.** Optional **Open with Plume** context menu and `.md` association. Uninstalling never touches your notes.
- **Appearance.** Light and dark themes, Windows 11 Mica backdrop, live UI scaling, English and Simplified Chinese.
- **Updates.** Plume updates itself from GitHub Releases. Downloads are SHA-256 verified, open tabs carry over, and a failed update rolls back ([design](docs/design/HOT_UPDATE_DESIGN.md)).

## Not supported yet

- macOS and Linux (Windows 10 / 11 and Windows Server 2016+ only)
- Custom CSS themes and typography presets
- Plugins
- Real-time collaboration and automatic background sync (syncing takes a click)
- Delta updates (each update downloads the whole `Plume.exe`)

## Download

| Package | Requirements |
| :--- | :--- |
| [Windows x64 installer](https://github.com/AlphaBrock/Plume/releases/latest) (`Plume-Setup-<version>-x64.exe`) | Windows 10 / 11 or Windows Server 2016+ |

- If SmartScreen appears on first launch, click **More info -> Run anyway**.
- Every release, its hot-update package and SHA-256 checksums are on [GitHub Releases](https://github.com/AlphaBrock/Plume/releases).

## Performance

<p align="center">
  <img src="assets/charts/performance-overview.en.svg" alt="Plume performance at a glance: 305 ms to first frame, 67 MB steady memory, 9.5 ms key to screen, 0.04% idle CPU, 18.2 MB installer, plus per-scenario load time, memory, typing latency and idle CPU" width="100%">
</p>

Measured by launching the real `Plume.exe` and timing from process creation:

| Scenario | Documents ready | Steady memory (Private) | Idle CPU (one core) | Key to screen (P50) |
| :--- | ---: | ---: | ---: | ---: |
| Empty window | **305 ms** | 67 MB | 0.04% | — |
| 1 file, 10 KB | **365 ms** | 91 MB | 0.23% | 7.8 ms |
| 1 file, 1 MB | **496 ms** | 107 MB | 1.9% | 9.5 ms |
| 1 file, 5 MB | **1.19 s** | 153 MB | 2.0% | 16.6 ms |
| 1 file with Mermaid, math and images | **379 ms** | 102 MB | 0.54% | 5.5 ms |
| 20 files, 10 KB each | **786 ms** | 98 MB | 2.4% | — |
| 10 files, 1 MB each | **2.13 s** | 130 MB | 1.7% | — |

- **Scrolling:** no frame took longer than 16.7 ms in any scenario.
- **In the background:** minimized, the working set drops to 2–20 MB and CPU to 0.05–1.2% of one core.
- **No helper processes** while editing; WebView2 starts only for PDF printing, video and a few complex SVGs.
- **Inside the engine:** parsing a 1 MB document (9,551 blocks) takes 155 ms, and one keystroke's edit work takes 0.55 ms.

<sub>Intel Core i5-12600KF / RTX 4070 SUPER / 180 Hz display, Windows 11, Release build. Load times from the 2026-12-14 run (median of 5), the other columns from the 2026-12-15 run. Method, raw data and known issues: [docs/BENCHMARK.md](docs/BENCHMARK.md). Reproduce with `pwsh -File scripts/benchmark.ps1`.</sub>

## Build from source

Requires the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml) (`x86_64-pc-windows-msvc`), plus Inno Setup 6.5+ to build the installer.

```powershell
# Unit and Markdown round-trip tests
cargo test

# Release build -> target\release\Plume.exe
cargo build --release

# Release build, installer and SHA-256 -> dist\
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-installer.ps1
```

<details>
<summary>Command-line flags and project layout</summary>

| Flag | Description |
| :--- | :--- |
| `Plume.exe <file.md> [...]` | Open Markdown files (a folder switches the workspace) |
| `--new-window` | Open a separate window instead of reusing the running one |
| `--dark` / `--light` | Theme for this session |
| `--chinese` / `--english` | UI language for this session |
| `--no-glass` | Turn off the Mica backdrop |
| `--register-integration` / `--unregister-integration` | Add or remove the Explorer menu and `.md` association |

```text
Plume/
├── src/
│   ├── main.rs        # Entry point, window creation, single-instance IPC
│   ├── markdown/      # Parser, RichDoc model, HTML AST, highlighting
│   ├── whiteboard/    # Whiteboard model, rendering, interaction, Excalidraw codec
│   ├── export/        # HTML, PDF (with outlines), Word
│   ├── media/         # Image cache, Mermaid and math engines, video
│   ├── storage/       # Settings, media library, crash recovery, file watching
│   ├── ui/            # Theme, typography, motion, i18n, editor canvas
│   ├── platform/      # Win32, WinHTTP, clipboard, shell integration, updater
│   ├── workspace/     # App shell: chrome, editing, views, tabs
│   └── tests/         # Editing, round-trip and performance tests
├── locales/           # UI strings (English, Simplified Chinese)
├── assets/            # Fonts, icons, screenshots, charts and posters
├── docs/              # Roadmap, design notes and the benchmark report
├── installer/         # Inno Setup script
├── scripts/           # Packaging and benchmark scripts
└── vendor/            # Patched GPUI Windows crates (gpui_platform_windows, gpui_renderer_d3d11) and markdown-rs
```

</details>

## Changelog

See [CHANGELOG.md](CHANGELOG.md) for what changed in each version.

## Acknowledgments

- **[quiet-md](https://github.com/s1dashu/quiet-md)** — design ideas for the Home view, settings, block dragging and export styles.
- **[GPUI](https://github.com/zed-industries/zed)** and **[gpui-kit](https://github.com/longbridge/gpui-kit)** — the GPU UI framework and component library.
- **[Excalidraw](https://github.com/excalidraw/excalidraw)** — the file format and hand-drawn style the whiteboard follows.
- **[mermaid-svg](https://github.com/xmiksay/mermaid)**, **[mathra](https://github.com/matheusmota-dev-br/mathra)**, **[STIX Two](https://github.com/stipub/stixfonts)**, **[JetBrains Mono](https://github.com/JetBrains/JetBrainsMono)**, **[Devicon](https://github.com/devicons/devicon)**, **[Material Icon Theme](https://github.com/PKief/vscode-material-icon-theme)**, **[markdown-rs](https://github.com/wooorm/markdown-rs)**, **[resvg](https://github.com/linebender/resvg)** and **[syntect](https://github.com/trishume/syntect)**.

Third-party licenses are listed in [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt).
## Community
- Thanks to [LinuxDO](https://linux.do/) for the support
## Star History

<a href="https://www.star-history.com/#AlphaBrock/Plume&type=date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=AlphaBrock/Plume&type=date&theme=dark" />
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=AlphaBrock/Plume&type=date" />
  </picture>
</a>
