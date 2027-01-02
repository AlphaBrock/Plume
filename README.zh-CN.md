<p align="center">
  <img src="icon.svg" width="72" alt="Plume">
</p>

<h1 align="center">Plume</h1>

<p align="center">
  <b>快速、原生的 Windows Markdown 编辑器。</b><br>
  用 Rust 编写，通过 GPUI 在 GPU 上绘制。笔记始终是磁盘上的普通 <code>.md</code> 文件。
</p>

<p align="center">
  <a href="README.md">English</a> · 简体中文
</p>

<p align="center">
  <a href="https://github.com/AlphaBrock/Plume/releases/latest"><img src="https://img.shields.io/github/v/release/AlphaBrock/Plume?label=release&color=2f6feb" alt="最新版本"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078d4" alt="支持 Windows 10 和 11">
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-dea584?logo=rust" alt="使用 Rust 和 GPUI 构建">
  <img src="https://img.shields.io/badge/installer-~18%20MB-2ea043" alt="安装包约 18 MB">
  <img src="https://img.shields.io/badge/license-MIT-6e7781" alt="MIT 许可证">
</p>

<p align="center">
  <a href="#下载"><b>下载</b></a> ·
  <a href="#功能">功能</a> ·
  <a href="#性能">性能</a> ·
  <a href="#从源码构建">构建</a> ·
  <a href="CHANGELOG.zh-CN.md">更新日志</a>
</p>

<p align="center">
  <img src="assets/posters/hero-bento.zh-CN.png" alt="Plume 编辑界面：左侧文件树，正文里嵌着手绘白板、公式和代码；下方是内置白板和 Mermaid 脑图" width="100%">
</p>

## 为什么选择 Plume

- **普通文件。** 工作区就是磁盘上的文件夹，不需要账号、不依赖云端、没有数据库；没改过的块按原字节写回，Git diff 保持干净。
- **又快又轻。** 不用 Electron，也不内嵌浏览器。空窗口约 0.3 秒就绪、占用 67 MB 内存，空闲时几乎不占 CPU，详见[性能](#性能)。
- **全部离线可用。** 公式、Mermaid 图表、白板、幻灯片以及 HTML / PDF / Word 导出都在本地完成。

## 功能

### 写作

- **所见即所得与源码模式。** 按 `Ctrl+/` 切换，光标和滚动位置双向保留，目标行会短暂高亮，方便找到。
- **Markdown 支持。** GFM 表格（`Ctrl+T`，可拖拽行列）、任务清单、GFM 提示块、带悬停预览的脚注、`[TOC]`、`==高亮==`、`<kbd>`、`<sub>`/`<sup>` 与 Emoji。
- **HTML 块。** 居中标题、徽章、`<details>`、`<picture>`、CSS 颜色和内联 `<svg>` 直接渲染；输入 `</` 自动补全最近未闭合的标签。
- **专注工具。** 专注模式（`F11`）、段落聚焦（`F8`）、打字机模式（`F9`）、三档页宽（标准、宽屏、全宽）和编辑区缩放（`Ctrl+滚轮`或双指捏合）。
- **粘贴网页和 Word 内容**时自动转成 Markdown，图片一并归档；`Ctrl+Shift+V` 粘贴为纯文本。
- **命令面板**（`Ctrl+P`）和可搜索的快捷键列表（`Ctrl+Shift+/`）。

### 代码、公式与图表

- **60 种语言的代码块。** 输入 ```` ``` ```` 选择语言；编辑区、源码模式和导出使用同一套配色。
- **公式。** `$...$` 与 `$$...$$` 由 [mathra](https://github.com/matheusmota-dev-br/mathra) 以 STIX Two Math 排版，支持 `\ce{}` 化学式。
- **Mermaid。** 原生绘制，文字清晰；可在卡片内缩放和平移，也可全屏查看。

<p align="center">
  <img src="assets/screenshots/editor-dark.zh-CN.png" alt="深色主题下的 Rust 代码高亮与 Mermaid 时序图" width="100%">
</p>

### 白板与幻灯片

- **白板。** 在任意文档里插入手绘风格白板（`Ctrl+Shift+D`），或打开自动保存的草稿白板（`Ctrl+Shift+B`）。支持形状、折线箭头、手绘、文字、图片、便签、评论和查找；白板保存为标准的 `.excalidraw.svg` 文件，可导出 SVG、PNG 和 `.excalidraw`。
- **幻灯片。** 按 `F5` 放映当前文档：标题和 `---` 自动分页，版式适配常见屏幕比例且没有黑边，放映时可用画笔（`P`）、激光笔（`K`）和橡皮擦（`E`）。

<p align="center">
  <img src="assets/screenshots/whiteboard.zh-CN.png" alt="内置白板：形状、箭头、便签与手绘笔迹" width="100%">
</p>

<p align="center">
  <img src="assets/posters/slides.zh-CN.png" alt="按 F5 放映：带画笔圈注的流程图和数据表，以及公式、白板和图片页" width="100%">
</p>

### AI 协作（预览）

- **接入 AI 工具。** Plume 自带 MCP 服务，可在「设置 → AI 工具」一键接入 Claude Code、Codex、Claude Desktop 和 Antigravity，让它们搜索、读取和修改工作区里的文档。默认关闭。
- **逐处审阅。** AI 的改动在正文里用红绿标出，可以逐处查看，再保留或撤销。
- **AI 面板。** 右侧面板显示进度、待审阅的文件和每一步的时间线；删除等操作要先经你同意。

<p align="center">
  <img src="assets/posters/ai-review.zh-CN.png" alt="AI 协作：左侧文件树，中间是红绿标出的改动，右侧是进度、待审阅文件和时间线" width="100%">
</p>

### 图片与媒体

- **粘贴或拖入**图片和视频，Plume 会去重并按日期归档到 `~/Pictures/Plume/` 与 `~/Videos/Plume/`。
- **上传图床：** 通过 [PicGo](https://github.com/Molunerfinn/PicGo) 上传，完成前先显示本地占位图。
- **图片查看器：** 支持缩放、平移和全屏（`F` / `F11`）；`<video>` 与 `<audio>` 可在文中直接播放。

### 文件与笔记

- **工作区与主页。** 在多个文件夹之间切换、浏览最近文档，或从资源管理器直接打开单个 `.md`。
- **标签。** 拖拽排序、中键关闭、`Ctrl+Shift+T` 重新打开；启动时大量标签按需延迟恢复。
- **全局搜索与替换。** `Ctrl+Shift+F` 搜索工作区里的全部 Markdown 文件，支持区分大小写、全词匹配和正则。
- **双向链接。** 用 `[[文件]]` 或 `[[文件#标题]]` 互相链接，大纲下方列出反向链接，重命名文件时可以一起更新。
- **版本历史。** 每次保存都会留下一个版本，可以对比并恢复；用 Git 同步的工作区还能看到每次提交时的样子和提交记录。
- **多端同步。** 用自己的 Git 仓库、S3 对象存储或 WebDAV 手动同步工作区；Syncthing、Dropbox、Nextcloud 等留下的冲突副本可以逐处合并。
- **安全编辑。** 磁盘上的外部修改即时重新加载，每篇文档都在 `%APPDATA%/Plume/` 保存崩溃恢复快照。

### 导出

- **HTML。** 单个文件，图片内联，带可收起的目录。
- **PDF。** A4 版式，带 H1–H6 书签。
- **Word（`.docx`）。** 保留表格、列表、代码高亮、图片和 Word 原生公式。

### Windows 集成

- **安装程序。** 可选「使用 Plume 打开」右键菜单与 `.md` 文件关联；卸载不会删除你的笔记。
- **外观。** 浅色与深色主题、Windows 11 Mica 材质、免重启界面缩放，支持中文和英文。
- **更新。** 从 GitHub Releases 自动更新，下载经 SHA-256 校验，已打开的标签无缝保留，失败自动回滚（[设计文档](docs/design/HOT_UPDATE_DESIGN.md)）。

## 暂不支持

- macOS 与 Linux（目前仅支持 Windows 10 / 11 与 Windows Server 2016+）
- 自定义 CSS 主题与排版预设
- 插件
- 实时协作，以及后台自动同步（同步需要手动点一下）
- 增量更新（每次更新都会下载完整的 `Plume.exe`）

## 下载

| 安装包 | 系统要求 |
| :--- | :--- |
| [Windows x64 安装程序](https://github.com/AlphaBrock/Plume/releases/latest)（`Plume-Setup-<版本>-x64.exe`） | Windows 10 / 11 或 Windows Server 2016+ |

- 首次运行如出现 SmartScreen 提示，点击「更多信息 -> 仍要运行」。
- 所有版本、热更新包和 SHA-256 校验值都发布在 [GitHub Releases](https://github.com/AlphaBrock/Plume/releases)。

## 性能

<p align="center">
  <img src="assets/charts/performance-overview.zh-CN.svg" alt="Plume 性能一览：启动到首帧 305 ms、稳定内存 67 MB、按键到上屏 9.5 ms、空闲 CPU 0.04%、安装包 18.2 MB，以及各场景的加载时间、内存、打字延迟和空闲 CPU" width="100%">
</p>

直接启动真实的 `Plume.exe`，从进程创建开始计时：

| 场景 | 文档就绪 | 稳定内存（Private） | 空闲 CPU（单核） | 按键到上屏（P50） |
| :--- | ---: | ---: | ---: | ---: |
| 空窗口 | **305 ms** | 67 MB | 0.04% | — |
| 单文件 10 KB | **365 ms** | 91 MB | 0.23% | 7.8 ms |
| 单文件 1 MB | **496 ms** | 107 MB | 1.9% | 9.5 ms |
| 单文件 5 MB | **1.19 s** | 153 MB | 2.0% | 16.6 ms |
| 含 Mermaid、公式和图片的单文件 | **379 ms** | 102 MB | 0.54% | 5.5 ms |
| 20 个 10 KB 文件 | **786 ms** | 98 MB | 2.4% | — |
| 10 个 1 MB 文件 | **2.13 s** | 130 MB | 1.7% | — |

- **滚动：** 所有场景下没有任何一帧超过 16.7 ms。
- **后台：** 最小化后工作集降到 2–20 MB，CPU 降到单核的 0.05–1.2%。
- **编辑时没有子进程；** 只有打印 PDF、播放视频和少数复杂 SVG 才会启动 WebView2。
- **引擎内部：** 解析 1 MB 文档（9,551 块）用时 155 ms，一次按键的编辑处理用时 0.55 ms。

<sub>Intel Core i5-12600KF / RTX 4070 SUPER / 180 Hz 显示器，Windows 11，Release 构建。加载时间取自 2026-12-14 测试（5 次中位数），其余各列取自 2026-12-15 测试。测试方法、原始数据和已知问题见 [docs/BENCHMARK.zh-CN.md](docs/BENCHMARK.zh-CN.md)，复现命令：`pwsh -File scripts/benchmark.ps1`。</sub>

## 从源码构建

需要 [`rust-toolchain.toml`](rust-toolchain.toml) 固定的 Rust 工具链（`x86_64-pc-windows-msvc`）；打包安装程序另需 Inno Setup 6.5+。

```powershell
# 单元测试与 Markdown 往返测试
cargo test

# Release 构建 -> target\release\Plume.exe
cargo build --release

# Release 构建、安装程序与 SHA-256 -> dist\
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-installer.ps1
```

<details>
<summary>命令行参数与目录结构</summary>

| 参数 | 说明 |
| :--- | :--- |
| `Plume.exe <file.md> [...]` | 打开 Markdown 文件（传入文件夹则切换工作区） |
| `--new-window` | 打开独立窗口，不复用已运行的实例 |
| `--dark` / `--light` | 本次启动使用的主题 |
| `--chinese` / `--english` | 本次启动使用的界面语言 |
| `--no-glass` | 关闭 Mica 材质 |
| `--register-integration` / `--unregister-integration` | 添加或移除右键菜单与 `.md` 文件关联 |

```text
Plume/
├── src/
│   ├── main.rs        # 入口、窗口创建、单实例 IPC
│   ├── markdown/      # 解析器、RichDoc 模型、HTML AST、语法高亮
│   ├── whiteboard/    # 白板模型、渲染、交互与 Excalidraw 编解码
│   ├── export/        # HTML、带书签的 PDF、Word
│   ├── media/         # 图片缓存、Mermaid 与公式引擎、视频
│   ├── storage/       # 设置、媒体库、崩溃恢复、文件监听
│   ├── ui/            # 主题、排版、动效、多语言、编辑画布
│   ├── platform/      # Win32、WinHTTP、剪贴板、系统集成、更新
│   ├── workspace/     # 应用外壳：界面、编辑、视图、标签
│   └── tests/         # 编辑、往返与性能测试
├── locales/           # 界面文案（英文、简体中文）
├── assets/            # 字体、图标、截图、图表与海报
├── docs/              # 路线图、设计文档与性能基准报告
├── installer/         # Inno Setup 脚本
├── scripts/           # 打包与基准测试脚本
└── vendor/            # 打过补丁的 GPUI Windows 平台层（gpui_platform_windows、gpui_renderer_d3d11）与 markdown-rs
```

</details>

## 更新日志

各版本的改动见 [CHANGELOG.zh-CN.md](CHANGELOG.zh-CN.md)。

## 致谢

- **[quiet-md](https://github.com/s1dashu/quiet-md)**：主页、设置、块拖拽与导出样式的设计灵感。
- **[GPUI](https://github.com/zed-industries/zed)** 与 **[gpui-kit](https://github.com/longbridge/gpui-kit)**：GPU 界面框架与组件库。
- **[Excalidraw](https://github.com/excalidraw/excalidraw)**：白板沿用的文件格式与手绘风格。
- **[mermaid-svg](https://github.com/xmiksay/mermaid)**、**[mathra](https://github.com/matheusmota-dev-br/mathra)**、**[STIX Two](https://github.com/stipub/stixfonts)**、**[JetBrains Mono](https://github.com/JetBrains/JetBrainsMono)**、**[Devicon](https://github.com/devicons/devicon)**、**[Material Icon Theme](https://github.com/PKief/vscode-material-icon-theme)**、**[markdown-rs](https://github.com/wooorm/markdown-rs)**、**[resvg](https://github.com/linebender/resvg)** 与 **[syntect](https://github.com/trishume/syntect)**。

第三方许可证见 [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)。

## 社区

- 感谢[LinuxDO](https://linux.do/)的支持

## Star History

<a href="https://www.star-history.com/#AlphaBrock/Plume&type=date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=AlphaBrock/Plume&type=date&theme=dark" />
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=AlphaBrock/Plume&type=date" />
  </picture>
</a>
