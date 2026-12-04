# Plume

[English](README.md) · **简体中文** · [更新日志](CHANGELOG.zh-CN.md)

基于 Rust 与 [GPUI](https://github.com/zed-industries/zed)（`gpui-kit`）构建的 Windows 本地优先、GPU 加速所见即所得桌面 Markdown 编辑器。

- **当前版本**：`v0.4.0`
- **支持平台**：Windows 10 / 11 及 Windows Server 2016+（`x86_64-pc-windows-msvc`；Win11 22H2+ 默认启用 MicaAlt）
- **存储方式**：本地纯文本 `.md` 文件，逐字节无损往返保存

---

## 核心能力

- **所见即所得 / 源码双模式**：即时行内排版渲染 + 语法高亮源码切换（`Ctrl+/`），原生 Windows 中文 IME 组合输入，无损往返序列化与 100 步撤销/重做。
- **GFM、HTML 与富块级编辑**：H1–H6 标题 + Scroll-Spy 大纲与实时 `[TOC]`、多级列表与任务清单、5 种 GFM Alert + 自定义 Emoji 提示块、可视化表格（`Ctrl+T`，支持行列拖拽与区域复制）、上标胶囊脚注（悬停预览与双向同步）以及所见即所得 HTML 块（`<details>`、居中标题、徽章、`<picture>`、多图横排）。
- **代码、公式、图表与媒体**：58 种语言语法高亮 + ```` ``` ```` 原版全彩 SVG 语言图标补全 + 内嵌 JetBrains Mono NL；离线 MathJax 3（`$...$` / `$$...$$`）；离线 Mermaid v11（含纯 Rust `mermaid-svg` 回退）；针对 `@font-face` / 滤镜 / `<foreignObject>` 等复杂 SVG 的 WebView2 2x 离屏光栅化；按日期指纹去重归档的媒体库（`~/Pictures/Plume`、`~/Videos/Plume`）与 `<video>` 内嵌播放。
- **带原生目录的多格式导出**：
  - **HTML**：单文件便携输出，自动内联 Base64 图片与 SVG 图表，内置可收起的 H1–H6 滚动跟随目录侧边栏。
  - **PDF**：离屏 WebView2 A4 静默打印 + 纯 Rust ISO 32000-1 `/Outlines` 书签注入（H1–H6 嵌套层级、UTF-16BE 中文标题、`/PageMode /UseOutlines`）。
  - **Word（`.docx`）**：纯 Rust OOXML 生成器，支持 HTML 块、表格、列表、代码高亮、图片嵌入与 LaTeX 转 Word 原生 OMML 公式。
- **工作区、高负载性能与 Windows 集成**：多工作区主页视图、多标签延迟恢复、`#191A1C` 深色画布与 MicaAlt 联动、免重启实时 DPI 缩放、按文件崩溃恢复（`%APPDATA%/Plume/`）、Inno Setup 安装/卸载程序、右键菜单与 `.md` 关联、单实例 IPC 以及基于 GitHub Releases 的方案 A 原子热更新（[设计文档](docs/HOT_UPDATE_DESIGN.md)）。

---

## 性能基准测试

内置可复现的 Release 压测套件 [`src/tests/perf_tests.rs`](src/tests/perf_tests.rs)：

- **测试环境**：Intel Core i5-12600KF (10C/16T) · 31.8 GB RAM · Windows 11 (Build 26100)
- **构建配置**：`cargo test --release`（Thin LTO；进程基线 RSS `9.01 MB` / Private `3.59 MB`）

```powershell
cargo test --release perf_benchmark_suite -- --ignored --nocapture
```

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

**高负载防卡顿核心设计**：

- **多标签延迟加载**：启动恢复 200 标签时仅解析活动文档，其余以路径占位，相比全量解析提速 `~238x`、内存降低 `~67x`，切换时按需解析。
- **全异步后台管线**：目录扫描、AST 解析、磁盘同步、字体预热、图片解码与 `resvg`/WebView2 光栅化全部移出 UI 主线程。
- **零额外 `stat` 目录扫描**：通过 `DirEntry::file_type()` 复用 Windows `FindNextFileW` 元数据，并按当前层优先配额保障根级文件展示（容量 5,000 条）。
- **视口虚拟化与版本缓存**：每帧仅挂载可见区上下约 36 块，大纲/编号/字数按 `(tab_id, revision)` 增量缓存，1 MB 文档单键 P99 仅 `1.33 ms`。

---

## 构建与打包

### 环境要求

- **Rust**：由 [`rust-toolchain.toml`](rust-toolchain.toml) 自动固定工具链（`x86_64-pc-windows-msvc`）
- **Inno Setup 6 / 7**：仅打包 Windows 安装程序时需要

### 常用命令

```powershell
# 运行单元测试与 Markdown 往返保真测试
cargo test

# 编译 Release 可执行文件 -> target\release\Plume.exe
cargo build --release

# 编译 Release + 打包安装程序与 SHA-256 -> dist\Plume-Setup-<version>-x64.exe
pwsh -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-installer.ps1
```

### 命令行参数

| 参数 | 说明 |
| :--- | :--- |
| `Plume.exe <file.md> [...]` | 打开一个或多个 Markdown 文件（传入目录时切换工作区） |
| `--new-window` | 绕过单实例 IPC 强制启动独立窗口 |
| `--dark` / `--light` | 指定本次启动的主题外观 |
| `--chinese` / `--english` | 指定本次启动的界面语言 |
| `--no-glass` | 禁用 Win11 MicaAlt 毛玻璃外壳 |
| `--register-integration` / `--unregister-integration` | 注册或卸载右键菜单与 `.md` 文件关联 |
| `--register-context-menu` / `--unregister-context-menu` | 仅开关 Markdown 右键菜单 |
| `--register-file-assoc` / `--unregister-file-assoc` | 仅开关 `.md` 文件关联 |

---

## 目录结构

```text
Plume/
├── src/
│   ├── main.rs            # 入口、全局 Shell 状态、窗口创建与单实例 IPC
│   ├── markdown/          # 块级/行内解析、HTML AST、RichDoc 模型、语法高亮与 Emoji
│   ├── export/            # 独立 HTML、离屏 WebView2 PDF + ISO 32000-1 书签、OOXML .docx
│   ├── media/             # 异步图片/SVG 缓存、Mermaid/MathJax/SVG WebView2 工作线程、内嵌视频
│   ├── storage/           # 配置、按日期归档媒体库、崩溃恢复、文件 IO 与目录监听
│   ├── ui/                # 主题与 MicaAlt、排版、动效、i18n、SVG 图标与 WYSIWYG 画布
│   ├── platform/          # Win32 DPI/材质、WinHTTP、剪贴板、系统集成与热更新引擎
│   ├── workspace/         # 应用主控（chrome / editing / editor_view / home_view / ops / overlays / tabs）
│   └── tests/             # 编辑行为、Markdown 往返保真与 Release 性能基准测试
├── locales/               # 内嵌中英文界面文案（en_US.json / zh_CN.json）
├── assets/                # JetBrains Mono NL 字体、58 种语言 SVG 图标、离线 Mermaid 与 MathJax
├── docs/                  # 架构文档（HOT_UPDATE_DESIGN.md）
├── installer/             # Inno Setup 安装脚本与语言包
├── scripts/               # Release 编译与打包脚本
└── vendor/                # 本地补丁版 gpui-pre-windows（WinServer 2016 兼容 + 实时缩放）
```

---

## 常用快捷键

按 `Ctrl+Shift+/` 或在「设置 -> 快捷键」中查看完整清单。

| 功能 | 快捷键 |
| :--- | :--- |
| 斜杠插入菜单 / 代码块语言补全 | 行首输入 `/` / ```` ``` ```` |
| 命令面板 / 设置中心 / 快捷键速查 | `Ctrl+P` / `Ctrl+,` / `Ctrl+Shift+/` |
| 所见即所得 / 源码切换 | `Ctrl+/` |
| 新建 / 打开 / 保存 | `Ctrl+N` / `Ctrl+O` / `Ctrl+S` |
| 关闭 / 切换 / 恢复标签页 | `Ctrl+W` / `Ctrl+Tab` / `Ctrl+Shift+T` |
| 显隐侧边栏 / 聚焦文件树 | `Ctrl+\` / `Ctrl+Shift+E` |
| 查找 / 替换 / 插入表格 | `Ctrl+F` / `Ctrl+H` / `Ctrl+T` |
| 粗体 / 斜体 / 行内代码 / 链接 | `Ctrl+B` / `Ctrl+I` / ``Ctrl+` `` / `Ctrl+K` |
| 专注模式 / 打字机模式 | `F8` / `F9` |
| 上下移动当前块 | `Alt+Up` / `Alt+Down` |

---

## 致谢与许可

Plume 的设计与实现受益于以下开源项目：

- **[quiet-md](https://github.com/s1dashu/quiet-md)**：极简界面哲学、主页文档卡片布局、设置分组、块拖拽手感与导出样式灵感。
- **[GPUI](https://github.com/zed-industries/zed)** 与 **[gpui-kit](https://github.com/longbridge/gpui-kit)**：GPU 加速原生桌面渲染框架与组件库。
- **[Mermaid](https://github.com/mermaid-js/mermaid)**、[MathJax](https://github.com/mathjax/MathJax)、[JetBrains Mono](https://github.com/JetBrains/JetBrainsMono)、[Devicon](https://github.com/devicons/devicon)、[Material Icon Theme](https://github.com/PKief/vscode-material-icon-theme)、[markdown-rs](https://github.com/wooorm/markdown-rs)、[resvg](https://github.com/linebender/resvg)、[syntect](https://github.com/trishume/syntect)。

完整第三方许可证清单见 [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)。
