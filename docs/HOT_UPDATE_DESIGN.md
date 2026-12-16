# Plume 热更新架构调研与设计方案

> 版本基线：Plume v0.3.1+（Rust 2024 + GPUI 0.3 / gpui-kit 0.12，目标平台 Windows 10/11 及 Windows Server 2016+）；升级到 gpui-kit 1.0 后后端换成官方 GPUI 0.3.0，交接协议是 Plume 自己的 serde 结构，不随之变化，但跨版本热更新需实测
>
> 当前决策：**先落地 方案 A（状态无损无缝热切换 / Live Handoff）**，并在架构层面预留向 **方案 C（混合分层热更新：资源层进程内零重启热加载 + 核心层方案 A）** 平滑演进的边界。

---

## 1. 背景与技术约束调研

### 1.1 GPUI 架构下的热更新边界

Plume 基于 Rust + GPUI（DirectX 11 / DirectComposition GPU 渲染），与 Electron / Web 应用存在本质区别：

1. **编译态 UI 树**：GPUI 的视图（`Render`）、事件分发、布局（Taffy）和文本排版全部静态编译为原生机器码并单文件链接在 `Plume.exe` 中，进程内不存在可动态 `eval()` 的 JS/DOM 引擎。
2. **资源与资产管线**：图标、多语言词条（`locales/*.json`）、字体、主题配色表等通过 `AssetSource` 与配置/缓存层加载，具备天然的热替换潜力。
3. **Windows NTFS 运行期二进制替换机制**：Windows 不允许原地覆盖或删除正在映射执行的 `Plume.exe`，但 **NTFS 允许对运行中的可执行文件执行 `MoveFileExW` / `rename`（例如重命名为 `Plume.exe.old`）**，随后即可把新版本二进制写入原路径 `Plume.exe`，待旧进程退出后由新进程启动时自动清理 `.old` 文件。

### 1.2 三种备选方案对比

| 维度 | 方案 A：状态无损无缝热切换（Live Handoff） | 方案 B：Rust 动态库（DLL）进程内热替换 | 方案 C：混合分层热更新（资源层零重启 + 核心层方案 A） |
| :--- | :--- | :--- | :--- |
| **实现机制** | 后台下载校验 → NTFS 原子换壳 → 全内存状态快照 → 启动新进程并握手确认 → 旧进程静默退出 | 主壳固定，编辑器核心编成 `plume_core.dll`，通过 `libloading` 卸载旧 DLL 并加载新 DLL | **Layer 1**：语言/主题/图标/脚本/模板走外置 `AssetSource` 覆盖层实现 0ms 进程内热载；**Layer 2**：Rust 内核/GPUI 升级走方案 A |
| **能否不关闭软件（用户视角）** | 窗口位置/大小、所有未保存标签页、光标、滚动位置完整保留，体感 ~200–350ms 无感切换，不弹出未保存拦截框 | 理论上不重建窗口，但 GPUI `Entity<T>` / `TypeId` 跨 DLL 重建仍需重建根视图 | 资源/配置/公式与图表引擎脚本 **0ms 零重启**；二进制核心升级无感切换 |
| **Rust / GPUI 兼容性** | **极佳**（100% 原生稳定 ABI，不破坏单文件分发与 LTO 优化） | **极差**（Rust 无稳定 ABI；`TypeId` 跨 DLL 不一致；GPUI 全局表/字体/GPU 纹理卸载极易 UB/崩溃） | **极佳**（无跨 DLL ABI 风险，完全兼容单文件 exe） |
| **故障回滚安全性** | **极高**（新进程未在超时内回传 `READY` 即自动把 `.old` 原子回滚，旧进程继续运行不丢字） | **低**（旧 DLL 回调或后台线程残留直接导致主进程闪退） | **极高**（资源层按版本目录隔离可随时回退；核心层继承方案 A 自动回滚） |
| **工程维护成本** | **低–中**（核心协议 < 600 行，无额外第三方依赖） | **极高**（需手工维护 C-ABI 边界并放弃大部分 Rust 泛型与 GPUI 宏） | **中**（在方案 A 基础上渐进叠加外置资源覆盖层即可） |

**结论**：直接否定存在严重稳定性与 ABI 风险的方案 B；**当前落地 方案 A**，并按照第 4 节的演进路线图平滑扩展至 **方案 C**。

---

## 2. 方案 A（状态无损无缝热切换）详细设计

### 2.1 端到端状态机

```text
[Idle]
  │ 用户点击「检查更新」（或后续扩展启动静默检查）
  ▼
[Checking] ── 请求 GitHub Releases API (releases/latest)
  │
  ├─ 无更新 / 404 ──▶ [UpToDate]
  ├─ 网络/解析错误 ──▶ [Failed]
  └─ 发现新版本 ────▶ [Available { version, html_url, exe_url?, sha256_url?, expected_size? }]
                         │
                         ├─ 仅含安装器（无 zip / 裸 Plume.exe 资产）──▶ 按钮「前往下载」打开 Release 页
                         └─ 含热更新 zip（或旧版裸 Plume.exe）资产 ──▶ 按钮「一键热更新」
                                                    │
                                                    ▼
                                              [Downloading { downloaded, total }]
                                                WinHTTP 流式下载至 staging 目录并实时回调进度
                                                    │
                                                    ▼
                                              [Installing]
                                                1. 校验下载文件 SHA-256 → zip 解压出 Plume.exe（CRC-32）→ 校验 PE 魔数 ("MZ")
                                                2. 序列化全工作区 HotHandoffSnapshot 到磁盘
                                                3. NTFS 原子换壳：Plume.exe -> Plume.exe.old，staging -> Plume.exe
                                                4. 创建每用户一次性命名管道 \\.\pipe\Plume.HotHandoff.<user>.<token>
                                                5. 拉起新进程：Plume.exe --hot-handoff <snapshot> --handoff-token <token>
                                                6. 等待新进程窗口首帧与状态还原后回传 READY（超时 12 秒）
                                                   （还原与通知须在 open_window 返回、Root 挂载之后执行，
                                                    在 build 闭包里弹通知会让新进程 panic，v0.5.0 即因此必然回滚）
                                                    │
                                                    ├─ 收到 READY ──▶ 提交换壳，跳过关闭拦截，旧进程静默退出
                                                    └─ 超时/启动失败 ──▶ SwapGuard 自动将 .old 回滚为 Plume.exe，
                                                                          删除临时快照，旧窗口保持运行并提示失败
```

### 2.2 全状态无损交接协议（`HotHandoffSnapshot`）

为保证用户在编辑多个未保存文档时也能零感知热更新，旧进程在切换瞬间将完整运行态写入 `%APPDATA%/Plume/hot-handoff-<pid>.json`：

- **窗口几何**：`x`, `y`, `width`, `height`, `maximized`（新进程按原坐标和最大化状态打开，视觉上原地衔接）。
- **全部打开标签页（`tabs`）**：
  - `file_path`: 磁盘路径（未命名文档为 `None`）
  - `content`: 当前内存中的完整 Markdown 正文（**含尚未保存的编辑内容**）
  - `dirty`: 是否存在未保存修改
  - `bom` / `crlf`: 原文件编码与换行格式
  - `cursor_block` / `cursor_offset`: 光标所在块与字节偏移
  - `scroll_y`: 编辑区精确滚动偏移
  - `mode`: 所见即所得 / 源码模式
- **工作区导航态**：`active_tab`、`show_home`、`home_settings_open`、`settings_page`、`sidebar_open`、`sidebar_tab`、`folder_root`、`from_version`、`to_version`。

**安全清理**：新进程读取快照后立即删除该临时文件；正常启动入口每次也会自动清理残留的 `Plume.exe.old`。

### 2.3 单实例管道协同与防冲突

Plume 正常启动时通过每用户命名管道 `\\.\pipe\Plume.SingleInstance.<user>` 转发路径给已有实例。在热更新交接期间，新旧两个进程会短暂共存约 200ms：

- 新进程检测到 `--hot-handoff <path>` 参数时，**主动跳过单实例转发检查**，直接初始化窗口并接管状态；
- `single_instance::spawn_listener()` 使用 `nMaxInstances = 8`，允许新进程在旧进程退出前即挂载监听实例，待旧进程收到 `READY` 后退出，新进程零空窗期无缝接管后续文件打开请求。

### 2.4 发布资产约定与校验规则

GitHub Release（`https://github.com/AlphaBrock/Plume/releases`）沿用语义化版本标签 `vX.Y.Z`：

| 资产文件名示例 | 用途 |
| :--- | :--- |
| `Plume-<版本>-windows-x64.zip`（内含 `Plume.exe`） | 方案 A 热更新包（v0.5.0 之后的版本）：下载后校验 zip 的 SHA-256，从中心目录取出 `Plume.exe`，经 `miniz_oxide` 解压并核对 CRC-32 与 PE 头部 |
| `Plume.exe` 或 `Plume-v0.3.2-windows-x64.exe`（不含 `setup`/`installer`） | 旧版 Release 的裸二进制资产；客户端仍兼容，但发版流程已不再上传 |
| `<资产名>.sha256` / `SHA256SUMS.txt` | 强完整性校验文件（标准 `sha256sum` 格式，纯 Rust SHA-256 校验，零外部依赖）；`SHA256SUMS.txt` 同时列出安装器、zip 与 zip 内 `Plume.exe` 的摘要 |
| `Plume-Setup-v0.3.2-x64.exe` | 首次安装器（若某版本仅上传安装器未上传独立 exe，界面自动退化为「前往下载」） |

> **旧客户端兼容**：v0.5.0 及更早版本只识别裸 `Plume.exe` 资产。发版改为只上传 zip 后，这些版本检查更新时会退化为「前往下载」，需手动安装一次新版本，之后即可继续一键热更新。

> **权限说明**：Plume 默认采用 Per-User 安装路径（`%LOCALAPPDATA%\Programs\Plume\Plume.exe`），普通用户即具备目录写权限，方案 A 热更新**无需触发 UAC 管理员提权弹窗**。若用户手工拷贝到了 `C:\Program Files` 等只读目录，重命名探测阶段会立即安全报错并提示改用下载页或手动替换，不会破坏原安装目录。

---

## 3. 未来向方案 C（混合分层热更新）的演进路线图

方案 A 已经彻底解决了 **Layer 2（原生核心 / GPUI 升级）** 的无感热更新问题；后续演进到 **方案 C** 只需在上方叠加 **Layer 1（进程内资源热载层）**，无需推翻方案 A：

### Phase 1（当前已完成）：方案 A 稳定基座
- GitHub Release 资产识别 + WinHTTP 流式进度下载 + 纯 Rust SHA-256 校验
- NTFS 原子替换 + `SwapGuard` 失败自动回滚 + 启动自动清理 `.old`
- `HotHandoffSnapshot` 全内存多标签交接 + 命名管道 `READY` 握手

### Phase 2：外置资源覆盖层（`OverlayAssetSource`）
- 在 `src/main.rs` 的 `Assets` 实现中，优先查询 `%APPDATA%\Plume\hot-assets\<bundle-ver>\`，未命中再回退内置 `include_bytes!` 与 `gpui_kit::assets::AllAssets`。
- 支持以下资产的 **进程内 0ms 热加载**（无需重启进程、不重建窗口）：
  1. **国际化词条**：`locales/zh_CN.json`、`locales/en_US.json` 及新增语种，热加载后调用 `cx.refresh_windows()` 立即全局刷新。
  2. **主题与语法高亮配色**：外置 JSON 配色表（亮/暗两套 `Palette` + 代码高亮 token 色板），下载后重新执行 `theme::apply(cx)` 瞬时生效。
  3. **离线渲染引擎**：公式（`mathra`）与 Mermaid（`mermaid-svg`）都已改为编译进程序的纯 Rust 引擎，不再内嵌脚本，随程序本体升级。
  4. **语言图标与模板清单**：代码围栏 50+ 语言 SVG 图标、Mermaid 模板、快捷键说明表。

### Phase 3：增量清单驱动的分层分发（`manifest.json`）
- Release 附带轻量 `manifest.json`，声明 `core_version`（Rust/GPUI 二进制版本）与 `assets_version`（资源层版本 + 各分片 SHA-256）：
  - 若仅 `assets_version` 递增 → 仅下载 KB~MB 级资源增量包，校验后切换符号/版本指针并 `cx.refresh_windows()`，**全程 0 进程重启**；
  - 若 `core_version` 递增 → 自动走 **方案 A** 无感热切换，同步携带全部未保存编辑状态进入新内核。
