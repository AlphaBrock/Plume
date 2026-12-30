# Plume 支持 Debian / Ubuntu 的实施方案

> 版本基线：Plume v0.7.6（`00f2bab`）· gpui-kit 1.0.0 / 官方 GPUI 0.3.0 · 调研日期 2026-12-30
>
> 状态：**设计稿，尚未移植任何产品代码**，等待确认第 10 节的待定问题。对应路线图 [ROADMAP.md](../ROADMAP.md) 的 R20。
>
> 当前建议：**可以做，分六个阶段**。第一版只支持 x86_64，提供 `.deb` 和便携 `tar.gz`；内嵌视频、动图播放、界面缩放等少数功能先降级。

文中的结论分两类：**[已核实]** 表示读过源码、跑过命令或看过官方页面；**[推断]** 表示还没有在真实 Linux 上验证，对应的验证安排在第 7 节的阶段里。没有标注的现状描述来自 Plume 仓库源码。

---

## 1. 结论

1. **可行。** GPUI 自带 Linux 后端，支持 Wayland 和 X11，输入法、分数缩放、文件对话框都已实现。Plume 现在的依赖组合已经默认打开这两个后端，不用换框架，也不用升级 gpui-kit。[已核实]
2. **编译障碍很小。** 对 `x86_64-unknown-linux-gnu` 做 `cargo check`，全部依赖通过，Plume 自身报 62 个错误，都是"找不到平台函数或 Windows 专用 crate"。临时补 50 行桩函数后，主程序和全部测试目标都通过类型检查。[已核实，见第 2 节]
3. **真正的工作量在行为上。** 大约 30 项系统能力要写 Linux 实现，其中有几处不处理会丢数据：Linux 路径区分大小写，而 Plume 现在按不区分大小写识别文件（第 4.3 节）。
4. **主要风险**：

| 风险 | 影响 | 应对 |
| :--- | :--- | :--- |
| 开发机上没有 Linux 环境，链接、启动、界面都没有验证过 | 后续所有结论都缺最后一步确认 | 阶段 0 先解决，这一步不过就不往下走 |
| 输入法在部分环境不稳定（X11 + fcitx5 有未修复的已知问题） | 中文输入是核心功能 | 阶段 0 就试输入法；Wayland 作为首选环境，X11 列出已知问题 |
| 显卡驱动差异 | 启动失败、黑屏或占用偏高 | 记录显卡和后端信息，启动失败时给出可读的提示 |
| 路径大小写、覆盖重命名、保存后丢失文件权限 | 丢数据 | 排在阶段 2，完成前不发布任何测试包 |
| WebView2 没有对应物 | PDF 导出和内嵌视频要换做法 | 第一版用已安装的 Chromium 系浏览器导出，视频交给系统播放器 |

---

## 2. 编译实测

### 2.1 环境 [已核实]

- 开发机是 Windows 11。`wsl --status` 返回未安装；PATH 上没有 Docker、Podman、QEMU、VirtualBox 或 VMware。
- 因此本次只做了交叉 `cargo check`，**没有链接，也没有运行**。安装 WSL 等系统软件需要先得到同意，见问题 1。

### 2.2 方法

- 在仓库外的临时副本里执行 `cargo check --locked --target x86_64-unknown-linux-gnu`。
- 本机没有 Linux 的 C 编译器和系统库，所以用空编译器代替 C 编译器，并跳过 freetype、fontconfig 的构建脚本。这只影响链接，不影响 Rust 类型检查。
- 临时副本和桩函数都没有进入提交。

### 2.3 结果 [已核实]

| 步骤 | 结果 |
| :--- | :--- |
| 依赖（gpui-kit、GPUI Linux 后端、wgpu、cosmic-text、zbus 等） | 全部通过 |
| Plume，不改代码 | 62 个错误、23 个警告 |
| Plume，补 50 行桩函数 | 0 个错误、150 个警告 |
| 加上 `--all-targets`（单元测试、`tests/mcp_stdio.rs`） | 0 个错误 |

62 个错误按原因分组：

| 缺少的东西 | 错误数 | 出现的模块 |
| :--- | ---: | :--- |
| `UI_FONT`、`MONO_FONT` | 16 | `ui/theme`、`media/image_cache`、`media/mermaid_engine`、`whiteboard`、`workspace` |
| 日期时间：`timestamp_slug`、`now_string`、`local_ymd`、`local_minute_stamp`、`local_minute_stamp_at` | 14 | `workspace`、`storage/media_library`、`whiteboard/platform`、`media/picgo`、`main` |
| 窗口：`set_dark_frame`、`backdrop`、`cursor_in_top_strip`、`bring_window_to_front`、`set_window_icon`、`flash_taskbar`、`enable_dpi_awareness` | 13 | `main`、`workspace` |
| 文件管理器与回收站：`reveal_in_explorer`、`open_folder_in_explorer`、`open_local_path`、`move_to_recycle_bin` | 11 | `workspace/ops`、`workspace/chrome`、`html_card/links` |
| `gpui_platform_windows`（动图、大图圆角，来自 vendor 补丁） | 4 | `media/image_cache` |
| `WinHttpClient`、`external_open_rx`、`system_locale` | 3 | `main` |
| `spell::SystemSpeller` | 1 | `spell` |

> **编译通过不等于能用。** 有些代码已经写了非 Windows 分支，但分支是空操作或直接返回错误，编译器不会提示。这些才是主要工作，见第 4 节。150 个警告多是 Windows 专用代码在 Linux 上变成死代码，CI 用的是 `clippy -D warnings`，需要一并整理。

---

## 3. GPUI 在 Linux 上的能力

以下内容读自 `gpui_platform_linux 0.3.0`、`gpui_renderer_wgpu 0.3.0`、`gpui 0.3.0` 源码。[已核实源码，运行效果待阶段 0 验证]

| 能力 | 现状 | 对 Plume 的影响 |
| :--- | :--- | :--- |
| 显示后端 | 有 `WAYLAND_DISPLAY` 用 Wayland，否则有 `DISPLAY` 用 X11 | 不用改。`WAYLAND_DISPLAY=''` 可以强制 X11，便于排查 |
| 渲染 | wgpu，Vulkan 优先，其次 OpenGL；接受软件渲染 | 虚拟机里能启动，但会慢 |
| 输入法 | Wayland 用 text-input-v3，X11 用 XIM；都有预编辑、提交和候选框定位 | 可用。X11 的预编辑没有光标和分段样式 |
| 分数缩放 | Wayland 用 fractional-scale；X11 读 `Xft.dpi` 等 | 跟随系统缩放没有问题 |
| 窗口装饰 | 默认要求系统画标题栏；GNOME 不提供，退回到应用自绘 | Plume 自绘标题栏，要明确要求客户端装饰，否则 KDE 上会有两条标题栏 |
| 自绘标题栏的点击 | `window_control_area` 在 Linux 上**没有任何作用** | 最小化、最大化、关闭、拖动、双击、右键菜单都要自己接，涉及 `workspace/chrome/top_bar.rs` |
| 文件对话框 | 只走 XDG 门户；标题固定为英文；不能同时选文件和文件夹 | 可用。缺门户时提示安装 `xdg-desktop-portal` |
| 剪贴板 | 文字、图片可用；**没有 HTML**；X11 上读不到文件列表 | 粘贴网页时先退回纯文本 |
| 拖放 | 拖入两边都有；拖出只有 Wayland | 可用 |
| 空闲耗电 | Wayland 按需出帧；X11 在窗口可见时按刷新率定时唤醒 | 与"空闲 CPU 0%"的目标有差距，需要在 X11 上实测 |
| 文字回退 | 汉字按语言回退到 `Noto Sans CJK SC` / `TC` / `HK` | 安装包要推荐 `fonts-noto-cjk`，否则汉字可能显示成方块 |
| 触摸屏、触控板惯性、COLRv1 表情 | 没有，上游有未关闭的 issue（[45](https://github.com/zed-industries/gpui/issues/45)、[51](https://github.com/zed-industries/gpui/issues/51)、[86](https://github.com/zed-industries/gpui/issues/86)） | 第一版接受 |

### 3.1 vendor 补丁在 Linux 上的对应

两个 vendor crate 只在 Windows 上编译，Linux 用的是上游原版：

| Windows 补丁 | Linux 是否需要 |
| :--- | :--- |
| Server 2016 兼容、字体变更重扫 | 不需要 |
| 按需出帧、按显示器刷新率 | Wayland 已有；X11 实测后再定 |
| 动图（GIF / APNG / WebP）原地换帧 | **需要替代**。第一版显示首帧，阶段 5 补上播放 |
| 大图圆角 | 改用元素自身的圆角，做不到就先用直角 |
| 界面缩放 70%–150% | 第一版隐藏这个设置，只跟随系统缩放；阶段 5 再评估补丁 |
| 触控板惯性 | 第一版没有 |
| 显存回收、最小化挂起 | 第一版空操作，先测占用再决定 |

---

## 4. Windows 依赖清单与处理决定

仓库里有约 150 处 `cfg`，分布在 36 个文件；`src/platform/windows/` 共 6 个文件，约 1,950 行。

### 4.1 平台函数

| 能力 | Windows 做法 | Linux 决定 | 阶段 |
| :--- | :--- | :--- | :---: |
| 界面字体、等宽字体 | 微软雅黑、Consolas 写死为常量 | 改成启动时从候选列表里挑已安装的：`Noto Sans CJK SC`、`Noto Sans SC`、系统默认；等宽用已内置的 JetBrains Mono NL | 1 |
| 日期时间、系统语言 | Win32 | `jiff`（已在依赖树中）；`LC_ALL` / `LC_MESSAGES` / `LANG` | 1 |
| 深色标题栏、Mica、任务栏图标、DPI 感知 | DWM / Win32 | Mica 返回"不支持"，自动走纯色主题；图标由 `.desktop` 和 `app_id` 决定；其余为空操作 | 1 |
| HTTP | WinHTTP | `ureq` + `rustls`，支持 `HTTPS_PROXY` 等环境变量；类型改名为中性的 `HttpClientImpl` | 3 |
| 打开文件夹、定位文件 | Explorer | 用 GPUI 的 `reveal_path` 和 `open_with_system` | 2 |
| 打开本地文件前的危险类型拦截 | Windows 扩展名表 | 另写 Linux 表：`.desktop`、`.sh`、`.run`、`.AppImage`、`.deb`，以及带执行权限的文件 | 2 |
| 回收站 | `IFileOperation` | `trash` crate（freedesktop 规范）；失败时明确报错，**不改为永久删除** | 2 |
| 单实例、AI 接入通道、热更新交接 | 带权限的命名管道 | Unix 域套接字，放在 `$XDG_RUNTIME_DIR/plume/`，权限 0600，并核对对方 UID | 3 |
| 拼写检查 | `ISpellChecker` | `spellbook` 读取 `/usr/share/hunspell`；没装词典时设置页说明要装哪个包 | 3 |
| 文件名按拼音排序 | `LCMapStringEx` | `icu_collator` | 3 |
| 内存与显存整理 | Win32 + vendor 补丁 | 第一版空操作 | 5 |
| 任务栏闪烁 | `FlashWindowEx` | GPUI 的激活请求，效果由桌面环境决定 | 3 |

### 4.2 功能模块

| 模块 | Linux 现状 | 决定 | 阶段 |
| :--- | :--- | :--- | :---: |
| 白板文字 `whiteboard/platform.rs` | 量字宽是近似值，画字返回空图：**文字看不见** | 用依赖树里的 `cosmic-text` + `swash` 实现测量和绘制；完成前不开放白板编辑 | 3 |
| 图片复制 | 返回错误 | 用 GPUI 剪贴板写图片 | 2 |
| 粘贴网页内容 `clipboard_html.rs` | 没有 HTML | 第一版粘贴纯文本；阶段 5 自行读取 `text/html` | 5 |
| PDF 导出 `export/printing.rs` | 固定返回失败 | 查找已安装的 Chrome / Chromium / Edge，用无头模式打印；找不到则导出 HTML 并用浏览器打开 | 3 |
| 视频 `media/video_player` | 空操作 | 显示封面，点击后用系统播放器打开；封面仍靠 ffmpeg | 2 |
| Mermaid | 纯 Rust 渲染可用，没有 WebView2 精修 | 保留纯 Rust 渲染 | 1 |
| PicGo | 只认 `APPDATA` | 读 `~/.config/picgo` | 3 |
| AI 接入 `agent/*` | 通道缺失，若干函数返回假值或错误 | 通道用 Unix 套接字；客户端配置路径按 XDG 规则补齐 | 3 |
| 检查更新 `about.rs` | 永远显示"已是最新" | 改为真实检查，只提示并打开下载页 | 4 |
| 右键菜单、文件关联 | 注册表 | `.desktop` 和 MIME 声明，由安装包负责 | 4 |
| 界面文案 | "资源管理器""系统回收站" | Linux 用"文件管理器""回收站"，中英文同步 | 2 |

### 4.3 涉及数据安全的行为差异

这一组**不会编译报错，但会造成数据丢失或错乱**，所以放在阶段 2 的最前面，并且每项都要有测试：

| 问题 | 位置 | 后果 | 处理 |
| :--- | :--- | :--- | :--- |
| 路径统一转小写后再计算标识 | `storage/recovery.rs`、`storage/history.rs` | `A.md` 与 `a.md` 共用恢复稿和历史版本，互相覆盖 | Linux 按原始字节比较；Windows 规则不变；macOS 按所在的卷判断 |
| `same_path` 等判断忽略大小写 | `storage/sidebar.rs`、`storage/prefs.rs`、`links/`、`storage/fs_watch.rs` | 把两个文件当成同一个 | 收拢成一个 `PathIdentity`，规则由平台层提供 |
| `\` 被当作分隔符 | 同上 | Linux 文件名里允许有 `\`，会识别错 | Linux 不做替换 |
| "只改大小写"的重命名跳过了重名检查 | `storage/sidebar.rs` 的 `rename_entry` | 已有 `A.md` 时把 `a.md` 改名会覆盖前者 | 使用 `renameat2(RENAME_NOREPLACE)` |
| `rename_no_clobber` 在非 Windows 上是普通重命名 | `agent/headless.rs` | AI 工具重命名时静默覆盖已有文件 | 同上；文件系统不支持时先检查再报错 |
| 保存用"临时文件 + 重命名" | `storage/fileio.rs` | 丢失原文件的权限位和扩展属性（符号链接已经处理好） | 把原文件的权限复制到新文件；补测试 |
| `pid_alive` 固定返回 `false` | `agent/discovery.rs` | 清理时删掉正在运行的实例的登记 | 用 `kill(pid, 0)` 判断 |
| `slot_owner_is_running` 固定返回 `false` | `workspace/tabs/mod.rs` | 第二个窗口接管第一个窗口的未保存草稿 | 同上 |

数据目录改为 `$XDG_DATA_HOME/plume`（默认 `~/.local/share/plume`），不使用代码里现有的 `~/.plume`。Linux 版还没有用户，不需要迁移。媒体库目录改用 `xdg-user-dirs`，因为中文系统上"图片"目录不叫 `Pictures`。

### 4.4 新增依赖

| crate | 用途 | 许可证 | 备注 |
| :--- | :--- | :--- | :--- |
| `ureq` + `rustls` | HTTP | MIT / Apache-2.0 | 当前 Linux 依赖树里没有 TLS 库；加密后端和体积在阶段 3 确认 |
| `trash` | 回收站 | MIT | |
| `spellbook` | 拼写检查 | MPL-2.0 | 与 Plume 的 MIT 可以共存；修改该库自身的文件时需要公开改动 |
| `icu_collator` | 拼音排序 | Unicode-3.0 | 先看体积增量，过大就退回按码点排序 |
| `jiff`、`rustix`、`cosmic-text`、`swash` | 时间、系统调用、白板文字 | — | 已在依赖树中，只是改为直接依赖 |

与 macOS 共用的放在 `[target.'cfg(unix)'.dependencies]` 下（`ureq`、`rustls`、`icu_collator`、`jiff`、`rustix`、`cosmic-text`、`swash`），其余放在 `cfg(target_os = "linux")` 下。Windows 的构建结果不变。

---

## 5. 平台层结构

```
src/platform/
├── mod.rs            # 门面：对外的函数名和签名只在这里定义一次
├── capabilities.rs   # 各系统可用的能力，以及主修饰键（Ctrl / Cmd）
├── path_identity.rs  # 路径比较规则，按文件所在的卷决定是否区分大小写
├── updater/          # 版本比较、校验等通用部分
├── windows/          # 现有实现，单实例和注册表集成移进来
├── unix/             # Linux 与 macOS 共用：套接字、进程判断、权限、HTTP、白板文字
├── linux/            # 字体、回收站、门户、.desktop、拼写
└── macos/            # 阶段 1 只放能编译的占位实现，见 MACOS_SUPPORT_DESIGN.md
```

规则：

1. **调用方不写 `cfg`。** 界面和编辑代码只调用 `platform::…`。能力不存在时由门面返回"不支持"，不在调用处判断系统。
2. **Windows 行为不变。** 现有实现只搬动位置。每个阶段都要跑 Windows 的 clippy 和全部测试。
3. **能力查询集中在一处。** 新增 `platform::capabilities()`，列出内嵌视频、动图、界面缩放、Mica、应用内更新等是否可用，设置页和菜单据此显示。
4. **名称保持中性。** `reveal_in_explorer` 改为 `reveal_in_file_manager`，`WinHttpClient` 改为 `HttpClientImpl`。改名单独一次提交，不混入行为改动。
5. **接口按三个系统设计，macOS 先只有占位实现。** 两个系统缺少的平台函数完全相同（见 [MACOS_SUPPORT_DESIGN.md](MACOS_SUPPORT_DESIGN.md) 第 2 节）。`unix/` 不使用 Linux 独有的接口，例如 `renameat2` 放在 `linux/`；共用依赖声明在 `cfg(unix)` 下。

---

## 6. 第一版的功能范围

### 6.1 与 Windows 一致

编辑、源码模式、表格、公式、代码高亮、Mermaid、全文搜索、双链、版本历史、异常恢复、大纲、演示模式、主题、HTML 导出、白板、AI 接入（MCP）、单实例、中英文界面。

### 6.2 降级或暂缺

| 功能 | 第一版表现 | 界面怎么说明 |
| :--- | :--- | :--- |
| 内嵌视频播放 | 显示封面，用系统播放器打开 | 播放按钮的提示写"用系统播放器打开" |
| GIF / APNG / 动态 WebP | 只显示首帧 | 不提示，写入发布说明 |
| PDF 导出 | 需要已安装 Chromium 系浏览器 | 找不到时提示"未找到 Chrome 或 Chromium，已改为导出 HTML" |
| 粘贴网页 / Word 格式 | 粘贴为纯文本 | 不提示，写入发布说明 |
| 界面缩放、Mica | 没有 | 设置项不显示 |
| 应用内更新 | 只检查，不安装 | 按钮为"打开下载页" |
| 触摸屏、触控板惯性 | 没有 | 写入发布说明 |

原则：**不适用的设置直接隐藏；用户主动触发但做不到的操作，用一句话说明原因。**

---

## 7. 实施阶段

每个阶段单独一个分支，通过验收再进入下一个。

### 阶段 0：Linux 环境与最小验证

- **内容**：准备 Linux 环境（问题 1）；用 GPUI 自带示例或临时桩函数版本的 Plume 链接并启动；试 fcitx5 和 ibus 中文输入、候选框位置、150% 缩放、窗口拖动；记录空闲 CPU 和内存。
- **涉及文件**：不改产品代码，结果写回本文。
- **验收**：窗口能打开，中文能输入，汉字显示正常。
- **不通过时**：先定位是驱动、桌面环境还是 GPUI 的问题，再决定是否继续。

### 阶段 1：能编译、能启动

- **内容**：建立平台门面和 `linux/` 目录；字体、时间、语言、数据目录；`main.rs` 里没有加条件的 Windows 调用；动图和圆角的依赖改为可选；窗口声明客户端装饰和 `app_id`；加入 Linux CI，以及只验证编译和测试的 macOS CI。
- **涉及文件**：`Cargo.toml`、`src/main.rs`、`src/platform/**`、`src/storage/mod.rs`、`src/media/image_cache/{mod,anim}.rs`、`src/ui/theme.rs`、`src/workspace/mod.rs`、`.github/workflows/ci.yml`。
- **验收**：Linux 上 `cargo build --release`、clippy 零警告、测试通过；能打开并显示 `.md`；Windows 的 clippy 和测试仍全部通过。

### 阶段 2：放心编辑和保存

- **内容**：**先完成第 4.3 节除 AI 接入外的全部数据安全项**；标题栏按钮、拖动和按钮左右顺序；文件管理器、回收站、危险文件拦截；图片复制；视频交给系统播放器；文案。
- **涉及文件**：`src/storage/{fileio,recovery,history,sidebar,prefs,fs_watch,media_library}.rs`、`src/links/`、`src/workspace/tabs/mod.rs`、`src/workspace/chrome/{top_bar,immersive}.rs`、`src/workspace/editing/pointer_clipboard.rs`、`src/media/video_player/`、`locales/*.json`。
- **验收**：同一目录下 `A.md` 和 `a.md` 的恢复稿、历史、标签页互不影响；重命名不覆盖已有文件；保存后权限位不变，符号链接仍是符号链接；结束进程后能恢复草稿；窗口按钮全部可用。

### 阶段 3：系统集成

- **内容**：HTTP；单实例和 MCP 的 Unix 套接字；`headless`、`discovery`、`setup` 的 Linux 实现；拼写；拼音排序；白板文字；PDF；PicGo。
- **涉及文件**：`src/platform/unix/`、`src/agent/{host,discovery,headless,setup}.rs`、`src/spell.rs`、`src/whiteboard/platform.rs`、`src/export/printing.rs`、`src/media/picgo.rs`、`src/media/image_cache/fetch.rs`。
- **验收**：第二次启动会把文件交给已有窗口；其他用户连不上套接字；`tests/mcp_stdio.rs` 在 Linux 通过，Claude Code 能读写文档；远程图片能显示；白板文字与 Windows 的换行位置基本一致；有无 Chromium 时 PDF 都有明确结果。

这一阶段较大，建议拆成三个独立分支：网络与 MCP、白板文字、拼写与 PDF。

### 阶段 4：打包与发布

- **内容**：`.deb`、`tar.gz`、桌面文件、图标、MIME 声明；更新检查；发布流程；中英文 README 和更新日志。
- **涉及文件**：`packaging/linux/`（新增）、`.github/workflows/release.yml`、`src/platform/updater/`、`src/workspace/home_view/settings_view/{about,system}.rs`、`README*.md`。
- **验收**：在干净的 Ubuntu 24.04、26.04 和 Debian 13 上 `apt install ./plume_*.deb` 后，能从应用菜单启动，双击 `.md` 能打开；卸载后没有残留的系统文件，用户数据保留。

### 阶段 5：补齐差距（发布后按反馈排序）

动图播放、HTML 粘贴、界面缩放、X11 空闲唤醒、显存整理、apt 源、arm64、Flatpak。

---

## 8. 测试与 CI

### 8.1 自动

| 任务 | 环境 | 内容 |
| :--- | :--- | :--- |
| 静态检查 | `ubuntu-latest` | `cargo clippy --locked --all-targets -- -D warnings` |
| 单元与集成测试 | 同上 | `cargo test --locked --release` |
| 启动冒烟 | 同上，Xvfb + Mesa 软件渲染 | 启动后打开样例文档、截图、退出 |
| 发布构建 | 基线容器内 | 构建并检查二进制依赖的最高 glibc 版本 |
| 安装测试 | Ubuntu 24.04、26.04、Debian 13 容器 | 安装、用 `Plume mcp` 子命令确认能启动、卸载 |

- 现有 `ci.yml` 只能手动触发，Linux 任务沿用同样的方式。
- 与 Windows 有关的测试改为按系统分组，不能为了通过而整体跳过。
- `ubuntu-latest` 在 2026 年 10–11 月已切换到 26.04，所以发布构建必须放进容器里，才能固定 glibc 版本。[[GitHub 公告]](https://github.blog/changelog/2026-09-17-ubuntu-26-generally-available-and-latest-migration)

### 8.2 手动矩阵

界面操作沿用现有的 `gpui_kit` 标准输入驱动和后台窗口截图，不使用桌面控制。输入法只能在真实桌面上由人确认。

| 环境 | 必测项 |
| :--- | :--- |
| Ubuntu 26.04 · GNOME · Wayland | 全部，首选环境 |
| Ubuntu 24.04 · GNOME · Wayland 与 X11 | 输入法、缩放、剪贴板、拖放 |
| Debian 13 · GNOME · Wayland | 安装、启动、输入法 |
| KDE Plasma · Wayland | 标题栏是否重复、最大化缝隙、fcitx5 |
| 虚拟机（软件渲染） | 能启动，能编辑 |

**已知问题要写进发布说明**：
- X11 + fcitx5 间歇性失效（[zed 58192](https://github.com/zed-industries/zed/issues/58192)，未修复即关闭）。
- GNOME Wayland 上 fcitx5 的候选框位置需要 Kimpanel 扩展（[fcitx 文档](https://fcitx-im.org/wiki/Using_Fcitx_5_on_Wayland)）。
- 非拉丁键盘布局下快捷键可能失效（[gpui 47](https://github.com/zed-industries/gpui/issues/47)）。

---

## 9. 打包与更新

### 9.1 同类应用的做法 [已核实官方页面]

| 应用 | 格式 | 更新 |
| :--- | :--- | :--- |
| [VS Code](https://code.visualstudio.com/docs/setup/linux) | `.deb`、`.rpm`、Snap、`tar.gz` | `.deb` 安装时加入微软 apt 源，由 apt 更新 |
| [Typora](https://support.typora.io/Typora-on-Linux/) | apt 源、`.deb`、Snap、`tar.gz` | apt；官方说明只在 Ubuntu 上测试 |
| [Obsidian](https://obsidian.md/download) | AppImage、`.deb`、Snap、社区 Flatpak | 应用内更新加手动更新安装包 |
| [Zed](https://zed.dev/docs/linux) | 脚本安装 `tar.gz` | 应用自更新；第三方打包可以关闭它。[要求提供 `.deb` 的 issue](https://github.com/zed-industries/zed/issues/13952) 有 43 票 |

### 9.2 系统版本与 glibc [已核实]

| 系统 | glibc | 支持截止 |
| :--- | :--- | :--- |
| Ubuntu 22.04 | 2.35 | 2027-05 |
| Debian 12 | 2.36 | LTS 至 2028-06 |
| Ubuntu 24.04 | 2.39 | 2029-05 |
| Debian 13 | 2.41 | LTS 至 2030-06 |
| Ubuntu 26.04 | 2.43 | 2031-05 |

来源：[Ubuntu 发布周期](https://ubuntu.com/about/release-cycle)、[Debian 版本](https://www.debian.org/releases/)、两家的软件包页面。

建议在 Ubuntu 22.04 容器里构建。二进制能在表中所有版本上加载，但**正式测试和承诺支持的是 Ubuntu 24.04、26.04 和 Debian 13**。

### 9.3 决定

- **`.deb` 为主**。依赖由 `dpkg-shlibdeps` 生成（libxcb、libxkbcommon、fontconfig、freetype 等）；运行时动态加载的 Vulkan / EGL 要手工写进 `Depends`；`xdg-desktop-portal`、`fonts-noto-cjk`、`fonts-noto-color-emoji` 写进 `Recommends`；`ffmpeg`、`hunspell-*`、`chromium` 写进 `Suggests`。
- **`tar.gz` 为辅**，供其他发行版和无管理员权限的用户使用。
- **应用内只检查更新。** `.deb` 的文件归 apt 管，应用不能自己替换。
- **apt 源放到阶段 5。** 它需要长期保管签名密钥和托管文件，等有实际用户再做。
- AppImage 与 `tar.gz` 用途重叠，Flatpak 的沙箱会限制工作区访问和本机 AI 工具，第一版都不做。

---

## 10. 待定问题

| # | 问题 | 建议 |
| :---: | :--- | :--- |
| 1 | Linux 环境用什么？ | **在开发机安装 WSL2 + Ubuntu 24.04**，用于构建、测试和基本界面检查；输入法和显卡另用一台真实的 GNOME 机器或虚拟机确认。安装 WSL 需要管理员权限，可能要重启。不想装的话可以只用 GitHub Actions 构建，但调试会慢很多 |
| 2 | 支持哪些版本？ | 承诺 Ubuntu 24.04、26.04、Debian 13；按 glibc 2.35 构建，让 22.04 和 Debian 12 也能运行，但不承诺 |
| 3 | 第一版要不要 arm64？ | 不要，只做 x86_64 |
| 4 | 发布格式？ | `.deb` + `tar.gz`，apt 源以后再做 |
| 5 | 是否接受第 6.2 节的降级？ | 接受。其中 PDF 依赖已安装的浏览器，影响最大，请重点确认 |
| 6 | 是否接受 `spellbook` 的 MPL-2.0 许可证？ | 接受，以普通依赖方式使用，不改它的源码 |
| 7 | 路线图原则"Windows 原生"是否改写？ | 改为"系统原生：能用系统自带能力的就不自己打包"，等阶段 1 完成后再改 |

---

## 11. 本次没有验证的内容

- 链接、启动、渲染、输入法、门户、剪贴板：都没有在 Linux 上运行过。
- Ubuntu 的 Chromium 是 Snap 包，可能读不到隐藏目录和 `/tmp`。这会影响 PDF 导出放临时文件的位置，阶段 3 要实测。
- X11 空闲唤醒的实际 CPU 占用，以及 wgpu 后端的内存占用。
- Wayland 上第二次启动时能否把已有窗口带到前面。这取决于激活令牌的传递，桌面环境可能拒绝。
- `ureq`、`icu_collator` 对二进制体积的影响。
