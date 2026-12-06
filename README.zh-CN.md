<p align="center">
  <img src="icon.svg" width="72" alt="Plume">
</p>

<h1 align="center">Plume</h1>

<p align="center">
  <b>面向 Windows 的原生 GPU 加速 Markdown 桌面编辑器</b><br>
  基于 Rust 与 GPUI 构建，专注高性能技术写作与多格式文档交付——逐字节无损 <code>.md</code> 往返保存、所见即所得与源码双模式、离线公式与 Mermaid 图表、HTML 块级渲染以及带原生目录结构的 HTML / PDF / Word 导出。
</p>

<p align="center">
  <a href="README.md">English</a> · 简体中文
</p>

<p align="center">
  <a href="https://github.com/AlphaBrock/Plume/releases/latest"><img src="https://img.shields.io/github/v/release/AlphaBrock/Plume?label=release&color=2f6feb" alt="最新版本"></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078d4" alt="支持 Windows 10 和 11">
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-dea584?logo=rust" alt="使用 Rust 和 GPUI 构建">
  <img src="https://img.shields.io/badge/installer-~14%20MB-2ea043" alt="安装包约 14 MB">
  <img src="https://img.shields.io/badge/version-v0.4.2-6e7781" alt="版本 0.4.2">
</p>

<p align="center">
  <a href="#下载"><b>下载</b></a> ·
  <a href="#功能">功能</a> ·
  <a href="#性能">性能</a> ·
  <a href="#从源码构建">构建</a> ·
  <a href="CHANGELOG.zh-CN.md">更新日志</a>
</p>

> [!NOTE]
> Plume 目前正在快速迭代。遇到 bug 或有建议，欢迎[提交 issue](https://github.com/AlphaBrock/Plume/issues)。

## 为什么选择 Plume

**📁 本地优先，逐字节无损往返。** 无需账号、不依赖云端，也不引入私有数据库。所有工作区直接对应磁盘目录，未编辑的 Markdown 块在保存时按原字节写回，确保 Git diff 干净可控，可与任意版本控制或同步工具无缝协同。

**⚡ 原生 Rust + GPUI 渲染管线。** 基于 [GPUI](https://github.com/zed-industries/zed)（`gpui-kit`）直接通过 GPU 绘制，摒弃 Electron 壳层开销；目录扫描、Markdown 解析、字体库预热与图片/SVG 光栅化全部异步移出主线程。实测 1 MB（9,551 块）大文档下连续输入 P50 仅 `0.67 ms`（P99 `1.33 ms`），在 120 Hz 高刷屏 `8.33 ms` 帧预算内依然游刃有余。

**✍️ 写作、渲染与交付一体化。** 支持所见即所得与语法高亮源码双模式一键切换（`Ctrl+/`），以纯 Rust 引擎离线渲染 LaTeX 公式、Mermaid 图表与所见即所得 HTML 块，并可直接输出带原生目录结构的单文件 HTML、ISO 32000-1 书签 PDF 与含 OMML 原生公式的 Word（`.docx`）。

## 功能

### 写作

支持 H1–H6 标题（侧边栏 Scroll-Spy 实时跟随 + 自动刷新的 `[TOC]` 目录卡片）、多级有序/无序/任务清单、引用、5 种 GFM Alert 与自定义 Emoji 提示块、可视化表格（`Ctrl+T`，支持行列拖拽重排、单元格区域框选复制与批量对齐）、上标胶囊脚注（悬停预览、底部强调卡片、双向跳转与二次修改实时同步），以及 `==高亮==`、`<kbd>`、`<sub>`/`<sup>` 与 Emoji 选择器。所有块级菜单支持在上方/下方快速插入新块，完整适配 Windows 中文 IME、100 步撤销/重做、专注模式（`F8`）与打字机模式（`F9`）。

### 代码、公式、图表与 HTML

- **58 种语言代码块**：行首输入 ```` ``` ```` 弹出支持别名模糊检索的下拉框，展示 58 种语言原版全彩 SVG 图标，内置 **JetBrains Mono NL** 等宽字体。
- **离线 LaTeX 与 Mermaid**：纯 Rust **[mathra](https://github.com/matheusmota-dev-br/mathra)** 公式（`$...$` 与 `$$...$$`，STIX Two Math 字体）与 **[mermaid-svg](https://github.com/xmiksay/mermaid)** 图表（支持块拖拽、5 种模板、高清 PNG 复制），完全离线，不启动浏览器内核。
- **HTML 块所见即所得、CSS 配色与标签补全**：直接渲染居中标题、徽章、按钮链接、`<picture>` 浅/深色资源、多图横排、跨块 `<details>` 折叠、`<font>`/`<span style>` 颜色样式、`<dl>`、`<progress>`、`<meter>`、`<ruby>` 与内联 `<svg>`，并在所见即所得与源码模式下均支持 `</` 闭合标签自动补全；依赖浏览器能力的复杂 SVG（`@font-face`、滤镜、`<foreignObject>`）通过离屏 WebView2 2x 光栅化并本地缓存。
- **自动归档媒体库与内嵌视频**：拖入或粘贴的图片与视频按内容哈希去重并按年/月/日归档至 `~/Pictures/Plume/` 与 `~/Videos/Plume/`；`<video>` 支持卡片内嵌播放。

### 用真实的文件夹整理

主页工作区支持宫格/列表视图、多工作区目录切换、最近文档与即时过滤，也可直接从资源管理器双击或右键打开单个 `.md` 文件。多标签栏支持拖拽排序、中键关闭、`Ctrl+Shift+T` 恢复、冷启动延迟恢复、`Ctrl+点击` 打开相对路径本地文件与 `#标题` 锚点、外部磁盘修改即时热加载（未保存冲突支持一键重载），以及按文件保存在 `%APPDATA%/Plume/` 的崩溃恢复快照。

### 带原生目录的多格式导出

- **独立 HTML**：单文件便携输出，自动内联 Base64 图片、代码高亮与 SVG 图表，内置可收起的 H1–H6 滚动跟随目录侧边栏。
- **A4 PDF**：离屏 WebView2 静默打印 + 纯 Rust ISO 32000-1 `/Outlines` 书签注入器，写入 H1–H6 嵌套书签树（UTF-16BE 中文标题、`/PageMode /UseOutlines`、不改缩放比例的定位坐标），Edge、Chrome、Adobe Acrobat 与 SumatraPDF 均可直接展开侧边栏目录。
- **Microsoft Word（`.docx`）**：纯 Rust 生成标准 OOXML，完整保留 HTML 块、表格、多级列表、代码高亮、嵌入图片以及 LaTeX 转 Word 原生 OMML 数学对象。

### 还有

- **深色与材质**：采用 JetBrains IDE 风格 `#191A1C` 深色编辑纸面，支持手动切换主题时同步刷新 Windows 11 MicaAlt 材质（也支持 `--no-glass` 纯色外壳）。
- **免重启实时缩放**：在设置中调整界面缩放即时生效；窗口最大化、还原或缩放时自动锚定当前编辑视口。
- **快捷键**：按 `Ctrl+Shift+/` 或打开「设置 -> 快捷键」查看全部绑定，按 `Ctrl+P` 打开全局命令面板。
- **中英文界面与多版本更新日志**：支持中英文切换，关于页版本说明按当前语言展示多版本时间线。
- **应用内无感热更新**：基于 GitHub Releases 的方案 A 热更新，支持 WinHTTP 流式进度下载、纯 Rust SHA-256 校验、NTFS 原子换壳、全内存多标签无缝交接与异常自动回滚（[设计文档](docs/HOT_UPDATE_DESIGN.md)）。

## 路线图

- [x] 所见即所得与语法高亮源码双模式，逐字节无损往返保存
- [x] GFM 表格、提示块、脚注、`[TOC]` 与 58 种语言原版 SVG 图标代码块
- [x] 纯 Rust 离线公式与 Mermaid、HTML 块所见即所得与复杂 SVG 2x 光栅化
- [x] 带原生目录的多格式导出：HTML 侧边栏、PDF `/Outlines`、Word `.docx`（OMML）
- [x] 高负载防卡顿：多标签延迟恢复、零额外 `stat` 目录扫描、全异步后台 I/O
- [x] Windows 安装/卸载程序、右键菜单与文件关联、单实例 IPC 与方案 A 热更新
- [ ] 图片资源上传图床
- [ ] 自定义 CSS 主题与排版预设
- [ ] 增量/差分热更新演进（方案 C）
- [ ] 跨平台支持（macOS / Linux）

## 下载

| 平台 | 安装包 | 系统要求 |
| :--- | :--- | :--- |
| **Windows**（x64 安装程序） | [Plume-Setup-0.4.2-x64.exe](https://github.com/AlphaBrock/Plume/releases/latest) | Windows 10 / 11 或 Windows Server 2016+ |
| **Windows**（热更新单文件） | [Plume.exe + SHA-256](https://github.com/AlphaBrock/Plume/releases/latest) | 供应用内无感热更新自动下载校验 |

- 运行安装程序即可安装，支持可选注册资源管理器右键菜单（「使用 Plume 打开」）与 `.md` 文件关联；卸载不会删除你的 Markdown 文档。
- 首次运行如出现 Windows SmartScreen 提示，点击「更多信息 -> 仍要运行」即可。
- 所有版本和 SHA-256 校验值均发布在 [GitHub Releases](https://github.com/AlphaBrock/Plume/releases)。

## 性能

使用内置 Release 基准压测套件（[`src/tests/perf_tests.rs`](src/tests/perf_tests.rs)）实测：

| 操作 | P50 | P95 | P99 |
| :--- | ---: | ---: | ---: |
| ⌨️ 1 MB 大文档单键编辑（9,551 块 + 36 块虚拟视口） | **0.67 ms** | 1.16 ms | 1.33 ms |
| 📑 200 标签冷启动恢复（延迟：1 活动 + 199 占位） | **7.64 ms** | 12.25 ms | 14.94 ms |
| 🌲 目录树扫描（3,000 `.md` / 150 目录 + 1,000 噪声） | **14.91 ms** | 17.44 ms | 20.16 ms |
| 🔍 200 标签外部变更探测（`stat`） | **5.85 ms** | 7.71 ms | 8.65 ms |

| | |
| :--- | :--- |
| Windows 安装包 | 约 14.3 MB |
| 进程基线内存 | RSS 约 9.0 MB（Private 约 3.6 MB） |
| 运行时 | 原生 Rust + GPUI，无 Electron |

<sub>Intel Core i5-12600KF (10C/16T) / 31.8 GB RAM，Windows 11 Build 26100，Release 构建（`Thin LTO`）。复现命令：`cargo test --release perf_benchmark_suite -- --ignored --nocapture`。</sub>

<details>
<summary>完整基准测试数据（13 项场景）</summary>

| 测试场景 | Avg | P50 | P95 | P99 | 内存（RSS / 增量） |
| :--- | ---: | ---: | ---: | ---: | :--- |
| 目录树扫描（500 md / 50 目录 + 300 噪声） | 4.77 ms | 4.66 ms | 5.39 ms | 6.53 ms | 10.55 MB (+1.12 MB) |
| 目录树扫描（3,000 md / 150 目录 + 1,000 噪声） | 15.40 ms | 14.91 ms | 17.44 ms | 20.16 ms | 13.10 MB (+1.97 MB) |
| 首页摘要扫描（200 篇 / 30 子目录 / 12 最近） | 17.73 ms | 17.51 ms | 25.53 ms | 25.96 ms | 11.79 MB (< 2 MB) |
| 200 标签冷启动恢复（延迟：1 活动 + 199 占位） | 8.00 ms | 7.64 ms | 12.25 ms | 14.94 ms | 13.28 MB (+1.44 MB) |
| 200 标签全量解析（6–60 KB 混合，40,160 块） | 9.52 ms/篇 | 7.22 ms | 21.37 ms | 23.67 ms | 110.32 MB (+97.04 MB) |
| 200 标签外部变更探测（200 次 `stat`） | 6.04 ms | 5.85 ms | 7.71 ms | 8.65 ms | +0.00 MB |
| 100 KB 大文档解析（960 块） | 22.39 ms | 22.31 ms | 24.21 ms | 24.62 ms | 48.81 MB |
| 100 KB 单键编辑 + 虚拟视口构建（36 块） | 0.07 ms | 0.07 ms | 0.08 ms | 0.08 ms | +0.24 MB |
| 500 KB 大文档解析（4,744 块） | 156.39 ms | 157.73 ms | 171.07 ms | 171.54 ms | 114.32 MB |
| 500 KB 单键编辑 + 虚拟视口构建（36 块） | 0.27 ms | 0.25 ms | 0.32 ms | 0.38 ms | +0.07 MB |
| 1 MB 超大文档解析（9,551 块） | 386.97 ms | 384.54 ms | 400.96 ms | 413.39 ms | 159.29 MB |
| 1 MB 单键编辑 + 虚拟视口构建（36 块） | 0.71 ms | 0.67 ms | 1.16 ms | 1.33 ms | +1.93 MB |
| ```` ``` ```` 58 语言模糊过滤与 SVG 光栅化 | < 0.01 ms | < 0.01 ms | < 0.01 ms | 0.01 ms | +1.41 MB（纹理缓存） |

</details>

## 从源码构建

需要 [`rust-toolchain.toml`](rust-toolchain.toml) 固定的 Rust 工具链（`x86_64-pc-windows-msvc`）；如需打包 Windows 安装程序，另需 Inno Setup 6 / 7。

```powershell
# 运行单元测试与 Markdown 往返保真测试
cargo test

# 编译 Release 可执行文件 -> target\release\Plume.exe
cargo build --release

# 编译 Release + 打包安装程序与 SHA-256 -> dist\Plume-Setup-<version>-x64.exe
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-installer.ps1
```

<details>
<summary>命令行参数与目录结构</summary>

| 参数 | 说明 |
| :--- | :--- |
| `Plume.exe <file.md> [...]` | 打开一个或多个 Markdown 文件（传入目录时切换工作区） |
| `--new-window` | 绕过单实例 IPC 强制启动独立窗口 |
| `--dark` / `--light` | 指定本次启动的主题外观 |
| `--chinese` / `--english` | 指定本次启动的界面语言 |
| `--no-glass` | 禁用 Windows 11 MicaAlt 毛玻璃外壳 |
| `--register-integration` / `--unregister-integration` | 注册或取消右键菜单与 `.md` 文件关联 |

```text
Plume/
├── src/
│   ├── main.rs            # 入口、全局 Shell 状态、窗口创建与单实例 IPC
│   ├── markdown/          # 块级/行内解析、HTML AST、RichDoc 模型、语法高亮与 Emoji
│   ├── export/            # 独立 HTML、离屏 WebView2 PDF + ISO 32000-1 书签、OOXML .docx
│   ├── media/             # 异步图片/SVG 缓存、原生 Mermaid 与公式引擎、SVG WebView2 工作线程、内嵌视频
│   ├── storage/           # 配置、按日期归档媒体库、崩溃恢复、文件 IO 与目录监听
│   ├── ui/                # 主题与 MicaAlt、排版、动效、i18n、SVG 图标与 WYSIWYG 画布
│   ├── platform/          # Win32 DPI/材质、WinHTTP、剪贴板、系统集成与热更新引擎
│   ├── workspace/         # 应用主控（chrome / editing / editor_view / home_view / ops / overlays / tabs）
│   └── tests/             # 编辑行为、Markdown 往返保真与 Release 性能基准测试
├── locales/               # 内嵌中英文界面文案（en_US.json / zh_CN.json）
├── assets/                # JetBrains Mono NL 字体、58 种语言 SVG 图标
├── docs/                  # 架构文档（HOT_UPDATE_DESIGN.md）
├── installer/             # Inno Setup 安装脚本与语言包
├── scripts/               # Release 编译与打包脚本
└── vendor/                # 本地补丁版 gpui-pre-windows（WinServer 2016 兼容 + 实时缩放）
```

</details>

## 近期更新

- **0.4.2**（12 月 6 日）：切换为纯 Rust 离线 `mermaid-svg` 与 `mathra` 引擎并通过 `memmap-fonts` 使 Mermaid 渲染提速约 120 倍，重构图片加载体验与原生大图灯箱，对齐 Typora 列表与子内容编辑体验，深度回收 GPU/堆内存与 6 秒可释放 `syntect`，加固重命名/删除/热更新场景崩溃恢复，将版本说明升级为设置内嵌子页，并新增基于 `vX.Y.Z` 标签的 GitHub Actions 自动发版流。
- **0.4.1**（12 月 4 日）：全面覆盖 HTML 块与行内 CSS 配色（`<font>`、`<span style>`、`<dl>`、`<progress>`、`<meter>`、`<ruby>`、内联 `<svg>`）、双模式 `</` HTML 闭合标签自动补全、跨块 `<details>` 折叠渲染、外部修改即时热加载与冲突一键重载、相对路径文件与 `#标题` 锚点跳转、`<sub>` 长说明自动换行、侧边栏/快捷键抽屉去闪烁优化、版本说明弹窗重构以及 UTF-8 字符边界切片安全修复。
- **0.4.0**（12 月 4 日）：新增 HTML 块所见即所得渲染、复杂 SVG 的 WebView2 2x 离屏光栅化、HTML 与 PDF 原生 H1–H6 目录书签、Word 完整 HTML 块导出、方案 A 无感热更新、58 种语言原版 SVG 图标、`#191A1C` 深色画布与 MicaAlt 同步、免重启实时缩放、窗口缩放视口锚定、全异步后台防卡顿优化、胶囊脚注升级、全块菜单上下插入以及双语多版本更新日志弹窗。
- **0.3.1**（12 月 4 日）：首个独立桌面版本，包含所见即所得与源码双模式、可视化表格、离线 MathJax 与 Mermaid、多工作区主页、自动归档媒体库、HTML/PDF/Word 导出与 Windows 系统集成。

完整更新记录见 [CHANGELOG.zh-CN.md](CHANGELOG.zh-CN.md) 与 [GitHub Releases](https://github.com/AlphaBrock/Plume/releases)。

## 致谢与第三方许可

Plume 的设计与实现受益于以下开源项目：

- **[quiet-md](https://github.com/s1dashu/quiet-md)**：极简界面哲学、主页文档卡片布局、设置分组、块拖拽手感与导出样式灵感。
- **[GPUI](https://github.com/zed-industries/zed)** 与 **[gpui-kit](https://github.com/longbridge/gpui-kit)**：GPU 加速原生桌面渲染框架与组件库。
- **[mermaid-svg](https://github.com/xmiksay/mermaid)**、[mathra](https://github.com/matheusmota-dev-br/mathra) 与 [STIX Two](https://github.com/stipub/stixfonts)、[JetBrains Mono](https://github.com/JetBrains/JetBrainsMono)、[Devicon](https://github.com/devicons/devicon)、[Material Icon Theme](https://github.com/PKief/vscode-material-icon-theme)、[markdown-rs](https://github.com/wooorm/markdown-rs)、[resvg](https://github.com/linebender/resvg)、[syntect](https://github.com/trishume/syntect)。

完整第三方许可证清单见 [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)。

## Star History

<a href="https://www.star-history.com/#AlphaBrock/Plume&type=date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=AlphaBrock/Plume&type=date&theme=dark" />
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=AlphaBrock/Plume&type=date" />
  </picture>
</a>
