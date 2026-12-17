# Changelog

**English** · [简体中文](CHANGELOG.zh-CN.md)

All notable changes to Plume are documented in this file.

## [Unreleased]

### Added

- **Paste from Web Pages and Word as Markdown**: Content copied from browsers, Word, Excel or Google Docs keeps its headings, lists (including Word's numbered lists), tables, links, code, quotes, bold, italic and strikethrough. Word's `mso-` styling is dropped. Embedded and local images are saved to the media library without duplicates, and remote images keep their links. `Ctrl+Shift+V` (or **Paste as Plain Text** in the context menu) pastes plain text, and the conversion can be turned off in Settings.
- **Search and Replace Across the Workspace**: `Ctrl+Shift+F` opens a search overlay, in the same frame as the command palette, that searches every Markdown file in the open folder, with match case, whole word and regular expression toggles. Results are grouped by file, with the lines around the selected match previewed below; arrow keys move between matches and Enter opens one and flashes the matching line. Replace expands as a second row: **Replace All** changes open documents in memory (undoable) and writes other files back on disk, keeping their encoding mark and line endings. The in-document find panel also gains a **Match Whole Word** toggle. The sidebar toggle now sits next to the Home button in the title bar, and the outline's box is now marked as a heading filter so it is not mistaken for search. The command palette now uses an 11px frame without a shadow.
- **AI Tool Access over MCP (preview)**: `Plume.exe mcp` runs Plume as an MCP server over stdio, so AI tools such as Claude Code, Codex and Antigravity can work with the Markdown documents in the workspaces you have opened in Plume: list, search and read them (as full text, as blocks with stable references, or as an outline), and create, edit block by block, replace text in, append to, rename and delete them (deleted files go to the Recycle Bin). It is off until you turn on Settings → AI Tools → "Allow AI tools to connect"; the same page connects Claude Code, Codex, Antigravity and Claude Desktop in one click (backing up the client's configuration first) or copies a configuration for other clients. Edits change only the targeted text and keep the rest of the file byte for byte, including BOM and line endings, and writes are recorded in `%APPDATA%\Plume\agent\activity.log`. When Plume is running, the tool works through the open window, over a named pipe that only your own Windows account can open: an edit to a document open in a tab goes into the editor as one undoable step and the rest of the page stays still. A document with no unsaved changes is saved right away; one with unsaved changes is changed in the editor only and left for you to save (or, with an option on, the edit is refused). Without a window, it works on the files directly.
- **Review AI Edits in Place**: Changes stay marked in VS Code's green and red until you review them, and the tab shows a dot. New content gets a green bar and added words a green highlight; the old version of a rewritten block sits above it with a red bar and removed words struck through on red; deleted blocks stay visible, struck through on red, where they were. A small bar at the bottom of the editor steps through the changes (‹ 2/3 ›) and offers **Keep**, **Undo**, a toggle that hides the comparison, and a next-file button; while a tool works it adds a spinner whose tooltip says what it is doing. Undo also saves again when the AI's edit had been saved, so the file on disk goes back too.
- **AI Panel and Approvals**: A right-hand AI panel, collapsed by default, opens from the title bar (its icon appears once an AI tool has been used, and the command palette can always open it). It shows the progress, the files to review and a timeline: one card per session marked in progress, done or disconnected, each step on a rail, words added and removed, a one-line excerpt of each edit, buttons to locate or undo a change, and reads folded into one row. It also tells you how many files were changed while Plume was closed. You choose which operations need your approval (by default, deleting): the request appears on the review bar, or in the AI panel when you are on the Home or Settings page; no answer in 60 seconds counts as Deny, and such operations are refused while Plume is closed. Opening a document for an AI tool never takes keyboard focus; when Plume is in the background its taskbar button flashes instead. When a file open in Plume is changed by another program, the reload keeps your place and flashes the changed blocks, and the timeline records it.

### Improved & Performance

- **gpui-kit 1.0 on the Official GPUI 0.3.0**: Plume now runs on gpui-kit 1.0 and the official GPUI 0.3.0 backend, with Plume's Windows patches (on-demand frames, touchpad inertia, GPU memory reclaim, UI scale, Windows Server 2016 support) carried over. A full benchmark round against the previous backend shows no regression.
- **Faster Launch**: System fonts are rescanned only when fonts are installed or removed, which saves about 80 ms on every launch.
- **Less Memory While Minimized**: Images on screen are released when the window is minimized (about 11 MB with one picture) and uploaded again on restore.

### Fixed

- Fixed the block handle of a divider hanging below its row, where it disappeared before it could be clicked.
- Fixed an in-app update failing while another Plume process, such as an AI tool's MCP server, was still running the old version.
- Fixed the release notes in About showing the unreleased section.

## [0.5.2] - 2026-12-16

### Added

- **More Insert Items in the Context Menu**: The editor's right-click menu now offers link, footnote, image, table, code block, math, Mermaid, callouts and divider, with a **More** submenu for quotes, lists, tasks, table of contents, emoji, whiteboard and HTML block.
- **Back to Whiteboard**: After following the missing-handwriting-font hint from a whiteboard, Settings scrolls straight to the font section and shows a **Back to whiteboard** button that reopens the same board once the font is installed.

### Improved & Performance

- **Sharper Images Without More Memory**: Images are now decoded at exactly the width they are shown at, in device pixels, using a high-quality Catmull-Rom filter, and drawn without a second resample. Text in screenshots stays crisp, and textures are never larger than what is on screen, so memory use does not grow and often drops.

### Fixed

- Fixed footnote references and superscripts sometimes rendering as plain text instead of a styled pill.
- Fixed SVGs that use CSS custom properties (`var(--…)`) still exporting with black fills in Word (.docx) documents.
- Fixed the whiteboard's file bar, tool bar and comments button overlapping in narrow windows; the tool bar now scrolls horizontally when space runs out.

## [0.5.1] - 2026-12-15

### Added

- **Accurate Source Mode Position Sync**: Switching between WYSIWYG and Source mode now keeps the same visual position even with soft-wrapped lines, tables, nested lists, and media cards, and the target line or block flashes briefly so you can find it. Added **Locate in Source** to the editor context menu and block handle menu, and the outline follows the scroll position in Source mode.
- **Table Select All**: `Ctrl+A` in a table now selects the current cell first, then the whole table, then the whole document.

### Improved & Performance

- **Frames Only When Needed**: Plume no longer redraws on every vertical blank. Frames are drawn only when something changes or an animation is running, and typing moves the caret directly instead of animating it. Idle wakeups drop about 80%, minimized CPU drops about 95% (to 0.05–1.2% of one core), and typing CPU drops by about two thirds.
- **Lower Idle CPU in Large Documents**: The caret blink no longer redraws the whole window many times a second, and the outline no longer copies every heading on each frame.
- **Memory Reclaimed Without Stutter**: Memory and GPU resources are reclaimed on scroll, document switch, and idle without interrupting animations. Media caches shrink on integrated-GPU and low-RAM machines, GPU buffers and glyph atlases are trimmed, and the swap chain is suspended while the window is minimized.
- **Smaller Hot Updates**: Updates now download a zipped `Plume.exe` and unpack it in the updater.
- **Page Width Transition**: Switching page width glides smoothly without stray guide lines.
- **README & Benchmark Report**: Rewrote both READMEs with screenshots, a performance overview chart, and a list of features not supported yet, and added the 2026-12-14 and 2026-12-15 runs to the benchmark report.

### Fixed

- Fixed SVGs that use CSS custom properties (`var(--…)`) rendering their fills black.
- Fixed a crash in the new process after a hot update caused by restoring the handed-off tabs before the window was ready.

## [0.5.0] - 2026-12-13

### Added

- **Built-In Excalidraw Whiteboard & Scratch Whiteboard**: Added a pure-Rust hand-drawn vector whiteboard editor embedded directly in the editor area with shapes, elbow-routed arrows, freehand drawing, text, embedded images, sticky notes, comments, on-canvas find, and SVG/PNG/`.excalidraw` export; boards persist as official `.excalidraw.svg` files with lossless Markdown round-trips, PicGo upload support, dark-mode SVG inversion, dirty-rect rendering, and an optional downloadable hand-drawn font in Settings -> Image. Also added a document-independent **Scratch Whiteboard** accessible from the top bar and command palette that auto-saves across sessions.
- **Slides Presentation Mode (`F5`)**: Play any Markdown document full screen as a presentation deck—headings and horizontal rules split slides automatically (with frontmatter rule overrides), speaker-note HTML comments stay hidden, and layouts fill 16:9, 16:10, 3:2, 4:3, and ultrawide screens without black bars while long slides scroll smoothly inside the page. Includes live pen (`P`), laser pointer (`K`), and eraser (`E`) annotations plus a collapsible bottom-left floating pill toolbar.
- **Immersive Focus Mode (`F11`) & Three-Step Page Width**: Added full-window Focus Mode (`F11`) with an auto-hiding floating top bar (while renaming `F8` to Focus Paragraph spotlight), and replaced the two-state wide-paper toggle with **Standard / Wide / Full** page widths selectable from preview cards in the More menu, Settings, or command palette with spring-gliding margin guide rails.
- **MIT License**: Added the `MIT` `LICENSE` file and declared `license = "MIT"` in `Cargo.toml`.

### Improved & Performance

- **Global Apple-Style Spring Motion & 180 Hz Frame Pacing**: Rebuilt interactive transitions on zero-relayout GPU subpixel analytic springs (`src/ui/motion.rs`) with bidirectional overlay enter/exit presence, Traveling Lens indicators (nav rail, top tab bar, sidebar outline, page-width picker, presenter toolbar), gliding/breathing WYSIWYG caret, bidirectional Enter/Backspace/Paste/Table row flow shifts, `Alt+Up/Down` block swap springs, smooth spring scrolling, and FLIP spring reflow for Home folder/document grids when toggling the shortcuts drawer, resizing, or sorting. Added `[profile.dev.package."*"] opt-level = 2`, paused offscreen pre-measurement during active animations, tightened viewport overscan, and added first-frame stall rebasing for smooth high-refresh rendering.
- **Redesigned Inline Video & Audio Cards with Seamless Playback**: Unified `<video>` / `<audio>` cards with Plume's card shell, left gutter media icons, a compact audio player layout, and a smoothly revealing wrapped HTML source drawer; replaced 1-bit GDI window clipping with GPU anti-aliased CSS framing (eliminating jagged black edges), added dedicated autoplay WebView2 offscreen staging and warm instance reuse for true one-click flicker-free playback, and synchronized playback visibility across focus mode, overlays, and tab switches.
- **Refined Code Palette, Native Mermaid Highlighting & Lightbox Zoom**: Introduced a unified role-based syntax highlight palette (`#2d2a2e` dark / `#faf6f4` light) shared across code blocks, source mode, and HTML/PDF exports, plus a zero-dependency Mermaid tokenizer and lightweight Mermaid card editor; Mermaid cards now display the full diagram with a **Zoom** button that opens the full-screen image viewer at up to 2x resolution.
- **Categorized Editor More Menu & Synced Shortcuts**: Reorganized the top-bar More menu into View, Document, and Utility groups with side submenus (View & Layout, Page Width, Present, File, Export), synced missing keyboard shortcuts, and standardized `Kbd` hint styling.

### Fixed

- Fixed bottom-clamped left block menus and `/` slash menus hard-jumping upward when opening taller secondary/tertiary submenus: cascading panels now anchor independently beside their parent (automatically flipping left near the right window edge) with bidirectional `SPRING_MENU` transitions.
- Fixed Home page folder and document lists not refreshing immediately after creating files or folders, and guarded async Home scans with a monotonic `scan_gen` while reconciling `browse_dir` on workspace switches.
- Fixed inline videos getting stuck on the loading spinner after scrolling the editor, and fixed long `<video>` HTML tags overflowing the inline source drawer.
- Fixed batch multi-file open cancellation, pending document open races, `reduce_motion` consistency across whiteboard/lightbox/FLIP animations, and stale exiting overlay snapshots or tab lens metrics lingering after close.

## [0.4.4] - 2026-12-09

### Added

- **Crisp, Zoomable Mermaid Diagrams**: Diagrams are rasterized at the exact card width (one texture pixel per screen pixel) with labels drawn as native GPUI text; the whole diagram is shown by default and can be zoomed with header buttons, `Ctrl+Wheel`, or trackpad pinch anchored at the pointer, then panned inside the card by hand-cursor drag, two-finger swipe, or wheel (chaining to the document at the edges), with a "show whole diagram" fit button. Zoom is capped at 2x natural size, 8 MB per raster, and 3200 px per side, and re-rasterizing is debounced during window resizes so memory stays flat.
- **Immersive Image Viewer with Full Screen**: Replaced the image dialog with an animated overlay that expands to cover the whole editor area (including the sidebar), plus a full-screen mode (header button, `F` / `F11`); zoom with `Ctrl+Wheel`, wheel, pinch, buttons, or keys anchored at the pointer, double-click to toggle fit / actual size, and drag or swipe to pan. The viewer loads the original image (capped at 4096 px / 12 MP) and releases its texture as soon as it closes.

### Improved

- **Reorganized Settings Pages**: Editor settings are regrouped from five groups into four (Display, Editing, Source Format, Focus Writing) with the most-used first; every page has shorter titles and one-line descriptions in both languages, and path inputs and browse buttons now match the 34 px dropdown height. No setting was removed.

### Fixed

- Fixed single tildes (such as `~1 ms` or `20~60`) being rendered as strikethrough in the editor and in HTML / Word (`.docx`) exports: strikethrough now requires GFM double tildes (`~~text~~`).
- Fixed the image property bar in tables landing far below the clicked image (often off screen): it now floats right under the selected image, clamped to the editor viewport, and image toolbars no longer paint over the image viewer.
- Fixed transparent images (such as SVGs) showing a grey drop-shadow backdrop in the image viewer.
- Fixed the mouse pointer staying a text cursor over the Find / Replace tabs and the empty parts of the Find panel.
- Removed the highlight background from the top bar Search and More buttons while their panel or menu is open; the Search icon still turns blue while Find is open.

## [0.4.3] - 2026-12-08

### Added

- **PicGo Image Upload & Image Settings Page**: Added a dedicated Settings -> Image page with insert actions, image syntax preferences, and PicGo (app) upload with connection verification; inserted images show an optimistic local placeholder that is seamlessly replaced by the uploaded URL.
- **Expanded Editor Settings & Proportional Zoom**: Added indent width and alignment, auto-pairing of brackets and Markdown markers, emoji autocomplete, active-block Markdown markers, copy/cut behaviors, a Windows CRLF default line ending, and typewriter centering; added proportional editor zoom via `Ctrl+Wheel` and trackpad pinch with a floating top-right HUD (+/- / Reset).
- **Source Mode Position Sync & Unified Find**: Caret and viewport positions are now preserved in both directions when toggling WYSIWYG and Source mode; Source mode uses the floating WYSIWYG Find/Replace panel with native match highlights and gains a six-level H1–H6 visual hierarchy with richer Markdown inline/block and fenced-code syntax highlighting.
- **Nested Code Blocks in Lists**: Typing ```` ```lang ```` + `Enter` (or picking a language from the fence menu) inside ordered, bullet, or task list items now creates a code block nested under the item while keeping ordered-list numbering.

### Improved & Performance

- **No More Large-Document Hangs**: Footnote definitions are indexed once per document (a 1 MB footnote-heavy file opens in ~6 s instead of >90 s); markdown-rs 1.0.0 is vendored under `vendor/markdown-1.0.0` with an indexed `EditMap`, so GFM table-heavy documents parse in linear time (5 MB: 113 s -> 2.5 s, identical AST); offscreen blocks are measured in small batches nearest the viewport first, and scrolling cost no longer grows with document size (5 MB: a saturated core -> 34–66% CPU).
- **Far Lower Parse & Steady-State Memory**: Block structure is parsed without inline constructs and documents over 512 KB are parsed in ~256 KB chunks (5 MB parse peak 1.44 GB -> 64 MB); inline views more than a few screens from the viewport are released every 2 seconds; documents of 256 KB+ are parsed one at a time; and `[TOC]` cards with 200+ entries are virtualized. End to end, a 5 MB document is ready in 1.18 s instead of 1.52 s and settles at 152 MB instead of 271 MB private memory, and opening ten 1 MB files peaks at 361 MB instead of 811 MB.
- **Smooth Typing in Large Source Documents**: Above 256 KB, edits shift existing highlights while restyling and re-parsing run in the background (with fenced-code highlights cached per block), and typing no longer recomputes stats and outline on every key; on a 5 MB document the UI-thread p99 stays at 4 ms while typing, and switching to WYSIWYG right after takes ~12 ms instead of a ~1.3 s synchronous parse.
- **Footnote Popover & Developer Tooling**: Footnote pills show a pointer cursor and an arrow-pointed hover popover; added an end-to-end benchmark harness (`scripts/benchmark.ps1`, report in `docs/BENCHMARK.md`) with `PLUME_BENCH_LOG` startup milestones, complexity scaling regression tests, and a manually triggered CI workflow running clippy (`-D warnings`) and the test suite.

### Fixed

- Fixed update checks failing with GitHub API HTTP 403 rate limits on shared proxy/NAT IPs: releases are now resolved through github.com web endpoints first with a proper `Plume/<version>` User-Agent, falling back to api.github.com only when needed.
- Fixed PicGo uploads hanging when the CLI launches the GUI or fills its output pipe; the placeholder is replaced only while it is still in the document, and cached clipboard images are kept until no open document or undo history can reference them.
- Fixed multiple windows overwriting each other's settings: each window now merges only the keys it changed into the latest settings file on disk.
- Fixed `Ctrl+A` in code, math, and HTML blocks: the first press selects the block and a second press selects the whole document.
- Fixed Find trimming leading and trailing spaces from the search query.

## [0.4.2] - 2026-12-06

### Added

- **Pure-Rust Offline Mermaid & LaTeX Math Engines**: Replaced the bundled WebView2 + Mermaid v11 / MathJax 3.2.2 pipelines with native pure-Rust `mermaid-svg` and `mathra` (embedded STIX Two Math subset with `mhchem`), removing `mermaid.min.js.zlib`, `mathjax-tex-svg-full.js.zlib`, and disk caches; HTML and Word (`.docx`) exports now typeset formulas directly on any thread without WebView2 preloading, leaving WebView2 exclusively for complex SVGs, inline video, and PDF printing.
- **Overhauled Image UX & Lightbox Viewer**: Added `gpui-kit` Skeleton/Spinner/ShimmerText loading placeholders, an in-place spinning reload button with request deduplication and toast feedback, an icon-only copy button, and a native `gpui-kit` Dialog image zoom viewer.
- **Typora-Style List & Sub-Content Editing**: Aligned list editing with Typora—`Backspace` at a list item start converts to aligned sub-content with ordered-list renumbering, `Enter` / double-`Enter` handles sub-content exits cleanly, `Tab`/`Shift+Tab` and `Ctrl+[/]` indent or outdent paragraphs, and sub-content list shortcuts maintain quote- and orphan-safe round-trip serialization.
- **Settings Release Notes Sub-View & Automated CI Releases**: Redesigned Release Notes as a native Settings -> About sub-view backed by `CHANGELOG.md` and `CHANGELOG.zh-CN.md` as the single source of truth across `build.rs`, `Plume.iss`, and `build-installer.ps1`, and added a GitHub Actions workflow triggered strictly by `vX.Y.Z` tags to build Windows x64 installer/hot-update assets with SHA-256 verification and bilingual release notes.

### Improved & Performance

- **~120x Faster Mermaid Rendering & Editor Polish**: Enabled `resvg` `memmap-fonts` with shared system font memory maps for ~120x faster Mermaid rendering, placed the Mermaid source editor above the rendered diagram with last-preview fallback, and kept the top-left Home icon neutral on the homepage to match other top-bar icons.
- **Deep GPU & Heap Memory Reclamation**: Lowered DirectX dedicated polychrome texture thresholds so column-width images allocate exact-sized textures and free immediately, decoded images at display column width (re-decoding full resolution only for copy/export), drained dropped GPU textures right after WYSIWYG frames and when switching to Home/Source mode, tightened image (32 MB), Mermaid (16 MB), and LRU math (512 entries / 16 MB) caches, bounded video metadata probing to a 2-worker pool, and added `PLUME_MEM_DIAG` diagnostics—eliminating 400 MB+ remote-image memory bloat.
- **Unified Releasable Syntect & Lazy Font/WebView2 Lifecycle**: Disabled `gpui-kit`'s bundled `syntect` and redundant default syntaxes in favor of a single on-demand `Arc<SyntaxSet>` shared across WYSIWYG, Source mode, and HTML/PDF/DOCX exports that releases after 6 seconds idle or immediately when closing documents; bypassed `system_fontdb` for pure-path SVGs and `mathra` formulas, removed startup font pre-warming, and tightened complex-SVG WebView2 idle shutdown to 8 seconds.
- **RichDoc Deduplication & Background Tab Hibernation**: Added 128-bit `RichBlock::content_fingerprint()` to replace full block clones in `BlockOrigin`, `MeasureKey`, and `stats_cache`, implemented `Arc` structural sharing in `UndoSnapshot`, and hibernated oldest clean background file tabs beyond 8 loaded tabs.

### Fixed

- Fixed crash-recovery drafts detaching or resurfacing as ghost documents across rename, move, delete, restart, and hot update: every tab's recovery entry (including background dirty tabs and case-only renames) is atomically relocated with old autosaves cancelled, deleted lazy tabs stay clean instead of becoming empty unsaved docs, startup restores all untitled drafts while skipping drafts owned by other running Plume instances, and hot-update handoffs carry untitled recovery slot IDs.
- Fixed soft line breaks reflowing when clicking into or out of paragraphs by preserving line-break layout consistently across focused and unfocused states.
- Fixed 27+ bugs across richtext/inline editing, the Find panel, HTML/DOCX/PDF export, Windows platform/updater/WebView2 lifecycle, file I/O, and workspace tab synchronization.

## [0.4.1] - 2026-12-04

### Added

- **Comprehensive HTML & Inline CSS Color Support**: Expanded the HTML AST parser (`html_ast`), inline renderer, GPUI cards (`html_card`), and Word (`.docx`) exporter to handle `<font color/size>`, `<span style="...">` (148 CSS3 named colors plus hex/rgb/rgba/hsl/hsla), `<dl>` definition lists, `<table>` `<caption>`/`colspan`/`bgcolor`, `<progress>`, `<meter>`, `<audio>`, `<iframe>`/`<embed>`/`<object>`, `<abbr>`, `<q>`, `<ruby>/<rt>/<rp>`, `<input type="checkbox">`, and inline `<svg>`.
- **HTML Closing-Tag Autocomplete**: Typing `</` in either WYSIWYG or Source mode automatically completes the nearest unclosed HTML tag from the active tag stack (e.g., `<font color="red"></` -> `font>`), while skipping void elements, comments, and non-HTML code blocks.
- **Multi-Block `<details>` Collapsible Sections**: Recognized `<details><summary>...</summary> ... </details>` blocks spanning Markdown tables, lists, or paragraphs as interactive collapsible sections with lossless round-trip serialization.

### Improved

- **External Hot-Reload & Conflict Recovery**: Removed the 3-second debounce on window-focus disk sync, added parent-directory file watching for standalone opened files, and added a clickable `34px` **Reload** button on unsaved external-conflict notifications.
- **Relative Local File & Anchor Links**: Unified `Ctrl+Click` navigation across WYSIWYG paragraphs, HTML cards, and link popovers so relative workspace/local `.md` links open in-app (other files via the OS default handler) and `#heading` anchors scroll smoothly to the target section.
- **Release Notes Modal & Shortcuts Search Polish**: Refactored the Settings -> About Release Notes modal with tinted category pills, grouped item cards, aligned circular bullets, bold lead highlighting, clean dividers, and a streamlined footer; increased the Settings -> Shortcuts search bar height (`40px`) and shortcuts drawer filter input (`34px`).

### Fixed

- Fixed long or rich `<sub>...</sub>` captions (such as benchmark notes with inline code or links) overflowing past the right edge of the editor by rendering them as line-wrapping compact captions while keeping short subscripts/superscripts (`H<sub>2</sub>O`, `x<sup>2</sup>`) as baseline-shifted atoms.
- Reduced editor content flicker when toggling the left sidebar or right shortcuts drawer by maintaining a persistent editor child slot, keying resize anchors on effective paper column width, and deferring scroll-anchor refreshes while panel animations are in motion.
- Fixed UTF-8 multi-byte and Emoji char-boundary slicing panics in `<sub>` caption detection and HTML closing-tag completion, and eliminated two duplicate `.hover()` debug assertions in the Home workspace rail and tab bar.

## [0.4.0] - 2026-12-04

### Added

- **WYSIWYG HTML Block Rendering**: Added a pure-Rust HTML AST parser (`html_ast`) and GPUI card renderer (`html_card`) for centered headings, badges, button links, multi-image strips, `<picture>` light/dark sources, inline styles, and collapsible `<details>` blocks without auto-expanding block 0 on document open.
- **Complex SVG Rasterization**: Added an offscreen WebView2 2x PNG rasterizer with disk caching (plus `resvg` `raster-images` support) for browser-dependent SVGs using `@font-face`, `<feDisplacementMap>`, `<feTurbulence>`, or `<foreignObject>`.
- **Native PDF & HTML Document Outlines**: Added a pure-Rust ISO 32000-1 PDF `/Outlines` bookmark injector (`pdf_outline`) with nested H1–H6 hierarchy, UTF-16BE titles, `/PageMode /UseOutlines`, and zoom-preserving `/XYZ null <top> null` destinations; added a collapsible scroll-spying H1–H6 outline sidebar to standalone HTML exports.
- **HTML Block Export for Word (`.docx`)**: Upgraded the OOXML `.docx` exporter to preserve HTML blocks—including headings, links, badges, multi-image rows, and `<details>`—with accurate sizing.
- **Scheme A Hot-Update Engine**: Implemented in-app hot updates via GitHub Releases, WinHTTP streaming download with progress bar, pure-Rust SHA-256 verification, NTFS atomic binary swap, and full in-memory multi-tab session handoff with automatic rollback (see `docs/HOT_UPDATE_DESIGN.md`).
- **58-Language Fence Picker with Authentic SVG Icons**: Typing ```` ``` ```` opens a searchable dropdown displaying authentic full-color SVG language icons with fuzzy alias matching.
- **Block Menu Insert Above & Below**: Added both Insert Above and Insert Below actions across all block context menus.
- **Settings & Multi-Version Changelog Dialog**: Switched General settings controls to dropdown selects, added a dedicated Shortcuts reference page listing all keybindings, streamlined About cards, and upgraded Release Notes to a bilingual master-detail multi-version timeline backed by `CHANGELOG.md` and `CHANGELOG.zh-CN.md`.

### Improved & Performance

- **Dark Mode & MicaAlt Theme Sync**: Adopted JetBrains IDE `#191A1C` dark editor canvas; fixed Windows 11 MicaAlt backdrop and titlebar refresh when switching themes independently of OS settings, and removed the stray background behind the Home top-bar icon.
- **Live UI Scaling & Viewport Anchoring**: Fixed manual UI scaling in Settings so changes apply immediately without restarting; added first-frame viewport anchoring for window maximize/restore/resize and Typora-style scroll compensation when collapsing expanded HTML or Math blocks above the viewport.
- **High-Load Performance & Zero-Stall Scrolling**: Moved system font warmup, image/SVG/Mermaid/MathJax disk I/O, and `resvg` rasterization off the UI thread; added lazy tab restore, zero-extra-`stat` directory tree scanning (`DirEntry::file_type()`), and a reproducible Release benchmark suite (`perf_tests.rs`).
- **Footnotes, Mermaid & Export Notification Polish**: Upgraded inline footnote references to superscript pills with hover preview and accent-bordered definition cards with bidirectional navigation and live re-update sync; enabled Mermaid block dragging and unified header icon styling; matched the export toast "Show in Folder" button height (`34px`) to the standard action button.

### Fixed

- Fixed display math (`$$...$$`) source input being clipped behind the block header when clicked.
- Fixed double-clicking inline HTML tags such as `<sub>` and `<sup>` collapsing back instead of selecting for editing.
- Fixed sidebar outline Scroll-Spy jumping to the bottom heading when scrolled back to the top.
- Fixed Home document cards showing directory paths instead of filenames and failing to align the sidebar file tree to the opened document's directory.
- Fixed `[TOC]` insertion adding an extra blank line whose removal reverted the rendered TOC back to raw text, and removed the redundant raw `[TOC]` edit menu entry.

## [0.3.1] - 2026-12-04

### Added

- **Core WYSIWYG & Source Dual-Mode Editor**: Built on Rust 2024 and GPUI (`gpui-kit`) with live Markdown rendering, syntax-highlighted source mode (`Ctrl+/`), native Windows IME composition, lossless round-trip serialization, and 100-step undo/redo.
- **Rich Block & Inline Editing**: Supported H1–H6 headings, live `[TOC]` cards, nested ordered/unordered/task lists, 5 GFM Alerts plus custom emoji callouts, visual table editing (`Ctrl+T`) with drag-reorder and cell-range copy, inline formatting, links, and footnotes.
- **Code, Math, Mermaid & Media**: Bundled 58-language code highlighting with JetBrains Mono NL, offline MathJax 3 LaTeX rendering, offline Mermaid v11 diagrams with pure-Rust fallback, drag/paste images, and inline `<video>` playback.
- **Workspace, Media Library & Recovery**: Included multi-workspace Home dashboard (grid/list views, search), multi-tab editor with external disk sync, deduplicated date-organized media archive (`~/Pictures/Plume`, `~/Videos/Plume`), and per-file crash recovery snapshots.
- **Multi-Format Export & Windows Integration**: Shipped single-file HTML export, headless WebView2 A4 PDF export, pure-Rust `.docx` export with native OMML math, Inno Setup installer/uninstaller, Explorer context menu, `.md` file associations, and single-instance IPC.
