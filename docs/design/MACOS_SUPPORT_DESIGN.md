# Plume 支持 macOS 的实施方案

> 版本基线：Plume v0.7.6（`00f2bab`）· gpui-kit 1.0.0 / 官方 GPUI 0.3.0 · 调研日期 2026-12-30
>
> 状态：**设计稿，尚未移植任何产品代码**，等待确认第 11 节的待定问题。对应路线图 [ROADMAP.md](../ROADMAP.md) 的 R21。
>
> 当前建议：**可以做，功能能比 Linux 更完整，但排在 Linux 之后。** 平台层一次设计，同时服务两个系统。开工前需要一台 Apple Silicon Mac 和付费的 Apple 开发者账号。

本文只写与 [LINUX_SUPPORT_DESIGN.md](LINUX_SUPPORT_DESIGN.md)（下称"Linux 方案"）不同的部分。Windows 依赖清单见它的第 4 节，平台层结构见它的第 5 节，这里不重复。

标注方式相同：**[已核实]** 表示读过源码、跑过命令或看过官方页面；**[推断]** 表示还没有在真实 Mac 上验证。

---

## 1. 结论

1. **可行，而且框架条件是三个系统里较好的。** macOS 是 Zed 的主要开发平台，GPUI 的 macOS 后端已发布在 crates.io，Plume 现在的依赖组合会自动选中它。[已核实]
2. **代码缺口和 Linux 完全相同。** 对 `aarch64-apple-darwin` 做类型检查，报出的 62 个错误与 Linux 逐条一致；套用同一份桩函数后，主程序和测试全部通过。[已核实，见第 2 节]
3. **降级更少。** 内嵌视频、网页格式粘贴、拼写检查都有系统能力可用。PDF 导出也有系统接口，但分页效果有不少负面反馈，要先做原型。
4. **额外工作在交互上。** Cmd 快捷键、全局菜单栏、红绿灯按钮、关窗与退出的区别，Linux 都没有。
5. **门槛在设备和账号。** 这台 Windows 电脑只能做类型检查。链接、运行、输入法和手感都需要 Mac；对外发布需要每年 99 美元的开发者账号。

| 主要风险 | 影响 | 应对 |
| :--- | :--- | :--- |
| 没有 Mac | 界面和输入法无法验证 | 没有实机就不进入阶段 M1 |
| 没有签名和公证 | 新版 macOS 上，用户要到系统设置里手动放行 | 公开发布前必须有账号 |
| WKWebView 打印分页不可靠 | PDF 导出可能空白或变成一整页长图 | 阶段 M0 做原型，不行就改用已安装的 Chromium 系浏览器 |
| 快捷键与系统冲突 | `Cmd+Shift+Q` 是注销，误触会退出登录 | 单独设计 macOS 键位，见 5.1 |
| 保存时丢失扩展属性 | 访达标签、权限丢失 | 与 Linux 的数据安全项一起处理 |

---

## 2. 编译实测

### 2.1 怎样避免影响共享缓存 [已核实]

本机 `PATH` 上的 cargo 是定制版，会自动清理所有项目共用的缓存。这次没有使用它，而是：

- 直接运行 Rust 1.100.1 工具链自带的官方 `cargo.exe`，确认其中不含共享缓存和清理代码；
- 使用单独的 `CARGO_HOME` 和输出目录；
- 检查前后对比共享缓存的文件清单、大小和时间，**没有任何变化**。

### 2.2 结果 [已核实]

| 步骤 | 结果 |
| :--- | :--- |
| 全部依赖 | 通过。GPUI 的 Metal 着色器文件只能在 Mac 上生成，用占位文件代替 |
| Plume，不改代码 | 62 个错误，与 Linux 的错误清单逐条相同 |
| Plume，套用 Linux 的 50 行桩函数，含全部测试目标 | 0 个错误 |

只检查了 Apple Silicon 目标，没有检查 Intel。**没有链接，没有运行。**

---

## 3. GPUI 在 macOS 上的能力

读自 `gpui_platform_macos 0.3.0`、`gpui_platform_apple 0.3.0`、`gpui 0.3.0` 源码。[已核实源码，运行效果待验证]

| 能力 | 现状 | 对 Plume 的影响 |
| :--- | :--- | :--- |
| 后端选择 | `gpui_platform` 在 macOS 上固定使用 `gpui_platform_macos`；都已发布，也已在 `Cargo.lock` 里 | 不用改依赖 |
| 渲染 | Metal。gpui-kit 打开了 `runtime_shaders`，着色器在启动时编译 | 构建时不需要 Metal 编译器；首次启动耗时要实测 |
| 最低系统 | GPUI 的着色器按 12.0 编译；Zed 声明的最低版本也是 [12.0](https://zed.dev/docs/installation) | 建议构建目标定为 12.0，见问题 4 |
| 处理器 | Apple Silicon 和 Intel 都支持 | 见 6.2 |
| 出帧 | macOS 14 起用窗口的 `CADisplayLink`，更早用 `CVDisplayLink`；窗口被完全遮住时停止 | 相当于 Windows 补丁里的按需出帧和多刷新率，**不需要移植** |
| 输入法 | 实现了 `NSTextInputClient`，含预编辑、候选框位置 | 中文输入可用，手感待实测 |
| 视网膜屏 | 使用系统缩放系数 | 不用改 |
| 毛玻璃 | 支持 `Blurred` 背景 | 可以替代 Mica |
| 剪贴板 | 文字、图片、文件列表；**没有 HTML** | HTML 要自己读，做法简单 |
| 原生视图嵌入 | `NativeView` 可以放入 `NSView`，GPUI 元素能盖在上面。**目前只有 macOS 支持** | 可以内嵌视频 |
| 自绘标题栏 | `window_control_area` 不起作用 | 拖动要改用 `start_window_move` |
| 文件拖出、菜单栏、程序坞菜单、文件打开事件 | 都有接口 | 见第 5 节 |
| 字体回退 | 先用指定的备选字体，再接系统回退列表 | 界面字体用 `.SystemUIFont`，中文由系统选择 |

### 3.1 vendor 补丁的对应

| Windows 补丁 | macOS |
| :--- | :--- |
| Server 2016 兼容、字体重扫 | 不需要 |
| 按需出帧、显示器刷新率、遮挡时降帧 | GPUI 已有 |
| 触控板惯性 | 系统的滚动事件自带惯性 [推断] |
| 大图使用独立纹理、及时释放 | GPUI 的 Metal 图集已有 |
| 动图原地换帧、大图圆角、界面缩放 | 没有，处理方式与 Linux 相同，做一次两边都能用 |
| 最小化时释放显存 | 没有，第一版空操作 |

---

## 4. 逐项决定

"共用"表示与 Linux 使用同一份实现。

### 4.1 平台函数

| 能力 | macOS 决定 | 共用 |
| :--- | :--- | :---: |
| 日期时间 | `jiff` | ✅ |
| 系统语言 | 读系统首选语言列表。从访达启动的应用通常没有 `LANG`，不能沿用 Linux 做法 | |
| 字体 | 界面 `.SystemUIFont`；等宽用内置的 JetBrains Mono NL；表情 `Apple Color Emoji` | |
| HTTP | `ureq` + `rustls`，另外读取系统代理设置。图形应用拿不到终端里的代理环境变量 | 大部分 |
| 打开、定位文件 | GPUI 的 `reveal_path`、`open_with_system` | ✅ |
| 危险类型拦截 | 另写列表：`.app`、`.command`、`.terminal`、`.workflow`、`.scpt`、`.pkg`、`.dmg`，以及带执行权限的文件 | 逻辑共用 |
| 废纸篓 | 直接调用 `NSFileManager` 的移到废纸篓接口，避免通过访达脚本触发授权弹窗 | |
| 拼写检查 | 系统的 `NSSpellChecker`，与 Windows 使用系统检查器的思路一致。现有代码在后台线程查词，能否这样调用要先确认 | |
| 拼音排序 | `icu_collator` | ✅ |
| 进程判断、文件权限 | `unix/` | ✅ |
| 重命名不覆盖 | `renamex_np(RENAME_EXCL)`，不是 Linux 的 `renameat2` | 接口共用 |
| 引起注意 | GPUI 的激活请求，程序坞图标跳动 | ✅ |

### 4.2 功能模块

| 模块 | macOS 决定 | 和 Linux 比 |
| :--- | :--- | :--- |
| 内嵌视频 | `WKWebView` 放进 GPUI 的 `NativeView`，沿用现有 HTML 播放页。支持的格式由系统决定 | **更好**，Linux 只能外部播放 |
| PDF 导出 | 首选 `WKWebView.printOperation`（macOS 11 起）；备选是已安装的 Chromium 系浏览器。见 4.3 | **可能更好** |
| Mermaid | 保留纯 Rust 渲染，不使用 WebView | 相同 |
| 粘贴网页内容 | 从系统剪贴板读 `public.html`，交给现有的 HTML 转 Markdown 流程 | **更好** |
| 图片复制 | GPUI 剪贴板 | 相同 |
| 动图 | 第一版显示首帧 | 相同 |
| 白板文字 | 与 Linux 共用 `cosmic-text` + `swash`。苹方字体可能不在常规字体目录里，读不到时退到冬青黑体或华文黑体 [推断] | 相同，多一个字体风险 |
| 单实例 | 从访达打开文件时，系统把文件交给已运行的应用，由 `on_open_urls` 接收。命令行直接启动第二个进程时，仍靠套接字转交 | 多一条路径 |
| AI 接入（MCP） | Unix 域套接字，放在每个用户私有的临时目录，权限 0600，用 `getpeereid` 核对用户。macOS 的套接字路径上限约 104 字节，要检查长度 | 大部分共用 |
| AI 客户端配置 | Claude Code、Codex、Antigravity 的路径都在用户目录下；Claude Desktop 改为 `~/Library/Application Support/Claude/` | 路径不同 |
| ffmpeg、PicGo、`claude` 命令 | 从访达启动时 `PATH` 很短，找不到 Homebrew 安装的程序。需要额外查找 `/opt/homebrew/bin` 和 `/usr/local/bin` | macOS 特有 |
| 文件关联 | 在 `Info.plist` 声明支持 Markdown，不抢占默认程序 | 声明方式不同 |
| 右键菜单集成 | 第一版不做 | 相同 |
| 应用内更新 | 第一版只检查并打开下载页 | 相同 |

数据目录为 `~/Library/Application Support/Plume`。媒体库视频目录是 `~/Movies/Plume`，不是 `Videos`。

### 4.3 PDF 导出为什么要先做原型

- 系统有两个接口，都从 macOS 11 起提供：`createPDF` 用于导出网页内容，`printOperation` 用于打印。[已核实官方文档]
- 开发者论坛反映 `createPDF` 会输出[一整页长图](https://developer.apple.com/forums/thread/803249)；`printOperation` 直接存成 PDF 时出现过[空白页](https://developer.apple.com/forums/thread/705138)和[崩溃](https://developer.apple.com/forums/thread/811901)。这些来自搜索摘要，论坛原文因访问验证没有打开。
- Plume 需要 A4 分页、固定边距、背景色和书签目录。书签由现有的 Rust 代码在生成后写入，可以继续使用。

**验收标准**：用一篇包含长表格、代码块、公式和 Mermaid 的文档导出，分页正确、文字可选、没有空白页。达不到就使用 Linux 的浏览器方案。

---

## 5. 平台习惯带来的改动

### 5.1 快捷键：Cmd 代替 Ctrl

现状：按键处理把 `control || platform` 当作同一个键，所以 Cmd 组合键**本来就会响应**。但有三个问题：

1. Ctrl 组合键也会触发命令，而 macOS 文本框里 `Ctrl+A`、`Ctrl+E`、`Ctrl+K` 是移动光标和删除。
2. 光标移动规则不同。现在 `Ctrl+←/→` 按词移动，直接映射会让 `Cmd+←/→` 变成按词移动，而 macOS 习惯是移到行首行尾。
3. 界面上的提示写死为 `Ctrl+…`：中英文语言文件各 27 行，另有速查抽屉、菜单和白板按钮。

**处理办法**：把"主修饰键"收进平台层，Windows 和 Linux 是 Ctrl，macOS 是 Cmd。提示文字改用占位符，按系统显示 `Ctrl+Shift+V` 或 `⇧⌘V`。

需要单独指定的键位：

| 功能 | 现在 | macOS 的问题 | 建议 |
| :--- | :--- | :--- | :--- |
| 引用块 | `Ctrl+Shift+Q` | `⇧⌘Q` 是注销 | `⇧⌘.` |
| 替换 | `Ctrl+H` | `⌘H` 是隐藏应用 | `⌥⌘F` |
| 行内代码 | `` Ctrl+` `` | `` ⌘` `` 切换同一应用的窗口 | `⌘E` |
| 白板里的 `Ctrl+M` | `Ctrl+M` | `⌘M` 是最小化 | `⌥⌘M` |
| 按词移动、删除 | `Ctrl+←/→`、`Ctrl+Backspace` | 系统习惯是 Option | `⌥←/→`、`⌥⌫` |
| 行首行尾、文档首尾 | `Home/End`、`Ctrl+Home/End` | 笔记本没有这些键 | `⌘←/→`、`⌘↑/↓` |
| 专注模式 | `F11` | 默认是显示桌面 | `⌃⌘F` 用于全屏，专注模式进菜单 |
| 放映、段落聚焦、打字机 | `F5`、`F8`、`F9` | 默认是媒体键，要按住 Fn | 保留，同时在菜单栏提供 |
| 切换标签 | `Ctrl+Tab` | macOS 应用也用 `⌃⇥` | 不变 |
| 快捷键速查 | `Ctrl+Shift+/` | `⇧⌘/` 打开帮助菜单搜索 | 放进帮助菜单，不设快捷键 |
| 打开链接、按住拖动 | `Ctrl+点击` | GPUI 会把它转成右键点击 [已核实] | `⌘+点击` |

以 Option 开头的字母组合会输入特殊字符，例如 `⌥F` 输入 `ƒ`，相关快捷键要换掉。建议的新键位要在阶段 M2 检查是否互相冲突。

### 5.2 全局菜单栏

- macOS 应用必须有菜单栏，否则用户找不到退出、设置和编辑命令。GPUI 提供 `set_menus`。
- 分组建议：Plume、文件、编辑、格式、显示、窗口、帮助。
- 菜单项需要 GPUI 的 Action，而 Plume 目前几乎所有命令都直接在按键处理函数里判断，只有 Tab 和 Shift+Tab 注册了 Action。
- **因此先要有一张命令表**：每条命令写明名称、快捷键、可用条件和执行函数，菜单栏、命令面板、速查抽屉和提示文字都从它取。这是 macOS 上最大的一块界面工作，也能消除现在多处手写快捷键的重复。

### 5.3 标题栏

- 使用系统红绿灯按钮，隐藏 Plume 自绘的三个窗口按钮，顶栏左侧留出位置。
- 拖动改用 `start_window_move`；双击调用 `titlebar_double_click`，遵循用户在系统设置里选择的动作。
- 全屏时红绿灯会消失，左侧留白要收回。

### 5.4 关窗与退出

现在关闭窗口就退出进程。macOS 的习惯是关窗后应用仍在程序坞里。

- `⌘W` 关闭标签页；没有标签页时关闭窗口。
- 关闭窗口后应用保留，点程序坞图标重新打开窗口（`on_reopen`）。
- `⌘Q` 退出，先走现有的"是否保存"询问。
- 系统注销或关机时，GPUI 没有提供取消退出的机会，所以要在退出回调里写入恢复稿。

### 5.5 文件名

- **大小写**：默认的 APFS 卷不区分大小写，但保留原样，与 Windows 相同。用户也可以格式化成区分大小写的卷。所以不能只按系统判断，要用 `pathconf(_PC_CASE_SENSITIVE)` 查询文件所在的卷。
- **Unicode 规范化**：同一个带音调的文件名可以有两种编码方式（NFC 和 NFD），在 APFS 上指向同一个文件，但按字节比较不相等。比较路径、匹配双链和计算恢复稿标识之前，要统一成 NFC；写回磁盘时保留原名。
- **扩展属性**：访达标签保存在扩展属性里。现有的"临时文件 + 重命名"保存方式会丢掉它们，要用 `fcopyfile` 复制元数据。

### 5.6 隐私授权

首次访问"文稿""桌面""下载"时，系统会弹出授权询问，工作区放在这些目录里的用户都会遇到。没有稳定签名的版本每次更新后可能重新询问。[推断]

---

## 6. 分发

### 6.1 签名与公证 [已核实官方页面]

| 问题 | 答案 |
| :--- | :--- |
| 需要付费账号吗？ | 需要。签名所用的 Developer ID 证书和公证都包含在 Apple 开发者计划里 |
| 多少钱？ | [99 美元/年](https://developer.apple.com/programs/enroll/)，各地区价格不同。公证不另外收费 |
| 个人可以注册吗？ | 可以，要用真实姓名注册 |
| 不签名会怎样？ | 从 macOS 15 起，[不能再用 Control+点击绕过检查](https://developer.apple.com/news/?id=saqachfa)。用户要先尝试打开，再到"系统设置 → 隐私与安全性"[点"仍要打开"](https://support.apple.com/en-us/102445) |

**结论**：未签名版本只适合自己和少数测试者使用，不适合公开发布。

### 6.2 安装包与处理器

- 格式为 `.dmg`，里面是 `Plume.app`，拖入"应用程序"安装。
- macOS 26 是最后支持 Intel Mac 的版本（来自 Apple 开发者文档的搜索摘要）；转译 Intel 应用的 Rosetta [只到 macOS 27](https://support.apple.com/en-us/102527)。[已核实]
- 建议**第一版只做 Apple Silicon**。GitHub 提供 Intel 运行器，以后可以低成本地加一个单独的 Intel 包。不做通用包，因为它要装两份程序，体积会明显变大。
- Homebrew：官方仓库要求应用[通过 Gatekeeper 检查](https://github.com/Homebrew/brew/blob/main/docs/Acceptable-Casks.md)。有签名后可以提交，在此之前不做。

### 6.3 不上 App Store

App Store 要求应用运行在沙箱里，只能访问用户选过的文件和目录。这与 Plume 的几项能力冲突：恢复上次的工作区需要保存授权书签，启动 ffmpeg、PicGo 和 AI 客户端受限，MCP 子命令也会受沙箱约束。[推断] 改造成本高，第一版不考虑。

### 6.4 更新

- 第一版只检查更新并打开下载页。
- 以后可以参考 Zed：下载 `.dmg`、挂载、替换 `.app`。替换前必须校验签名；应用所在位置不可写时改为提示手动更新。现有的 Windows 热更新交接不移植。

### 6.5 同类应用 [已核实官方页面或源码]

| 应用 | 安装包 | 处理器 | 更新 | 最低系统 |
| :--- | :--- | :--- | :--- | :--- |
| [Zed](https://zed.dev/docs/macos) | `.dmg`、Homebrew | Intel 和 Apple Silicon 分开打包 | 应用内自动更新 | 12.0 |
| [VS Code](https://code.visualstudio.com/docs/setup/mac) | `.dmg` | 通用包和两种单独的包 | 本次没有核对 | 本次没有核对 |
| [Typora](https://support.typora.io/Typora-on-macOS/) | 直接下载 | 原生支持 Apple Silicon | 本次没有核对 | 12.0 |
| [Obsidian](https://obsidian.md/download) | 直接下载 | 通用包 | 本次没有核对 | 本次没有核对 |

Zed 的[打包脚本](https://github.com/zed-industries/zed/blob/main/script/bundle-mac)使用 Developer ID 签名，打开强化运行时，构建目标固定为 12.0，可以直接参考。

---

## 7. 开发与验证条件

### 7.1 各环境能做什么

| 工作 | 这台 Windows | GitHub Actions 的 macOS | 实体 Mac |
| :--- | :---: | :---: | :---: |
| 写代码、类型检查 | ✅ | ✅ | ✅ |
| 链接、单元测试 | ❌ | ✅ | ✅ |
| 打包、签名、公证 | ❌ | ✅ | ✅ |
| 启动冒烟和截图 | ❌ | 可能可以 [推断] | ✅ |
| 中文输入、触控板、多显示器、性能 | ❌ | ❌ | ✅ |

**必须有一台实体 Mac。** 只靠 CI 可以得到能编译的版本，但无法判断输入法、滚动和窗口行为是否正常。

### 7.2 CI 费用 [已核实]

- Plume 是公开仓库，[标准运行器免费](https://docs.github.com/en/billing/concepts/product-billing/github-actions)，包括 macOS。
- 如果以后改为私有仓库，标准 macOS 运行器是[每分钟 0.062 美元](https://docs.github.com/en/billing/reference/actions-runner-pricing)，约为 Linux 的 10 倍。
- 可用的标签有 `macos-15`、`macos-26`（Apple Silicon，3 核 7 GB）和 `macos-15-intel`、`macos-26-intel`（4 核 14 GB）。建议固定版本，不用 `macos-latest`。
- 签名证书和公证密钥存放在仓库的 Actions 机密里，只允许发布流程读取。

---

## 8. 与 Linux 对比

### 8.1 工作量

| 工作 | Linux | macOS | 能否共用 |
| :--- | :---: | :---: | :--- |
| 平台门面、`main.rs` 清理、能力查询 | 中 | — | ✅ 做一次 |
| 路径识别、保存、重命名、进程判断 | 中 | 小 | 接口和测试共用，系统调用分开写 |
| HTTP、单实例、MCP | 中 | 小 | 大部分共用 |
| 白板文字 | 大 | 小 | ✅ 共用，字体查找不同 |
| 拼写、废纸篓、系统语言 | 中 | 中 | ❌ |
| PDF | 小 | 中 | 浏览器方案共用 |
| 内嵌视频 | 不做 | 中 | ❌ |
| 标题栏 | 小 | 小 | 拖动部分共用 |
| 快捷键、菜单栏、窗口生命周期 | 几乎没有 | **大** | 命令表对三个系统都有用 |
| 打包和签名 | 中 | 中 | ❌ |

macOS 一栏假设 Linux 已经完成。如果反过来先做 macOS，共用部分的工作量就落在 macOS 上，总量基本不变。

### 8.2 风险与成本

| | Linux | macOS |
| :--- | :--- | :--- |
| 开始的条件 | 安装 WSL2，免费 | 一台 Mac |
| 持续费用 | 无 | 99 美元/年 |
| 框架成熟度 | 够用，已知问题较多 | 更成熟 |
| 环境差异 | 大：发行版、桌面、显卡、输入法组合多 | 小：系统版本和硬件有限 |
| 第一版功能 | 视频、PDF、粘贴有降级 | 接近 Windows |
| 界面改动 | 少 | 多 |

### 8.3 建议

1. **先做 Linux。** 环境免费，今天的电脑就能开始；界面改动少，能先把平台层和数据安全项做扎实。
2. **平台层阶段同时服务两个系统。** 两边的编译缺口完全相同，分开做只会重复。Linux 方案的阶段 1 和阶段 2 按三个系统设计接口，CI 从阶段 1 起加入 macOS 的编译和测试，避免以后返工。
3. **什么情况下应该反过来**：如果你已经有 Apple Silicon Mac，也愿意付账号费用，而且更看重第一版的完整度，可以先做 macOS。

---

## 9. 实施阶段

前提：Linux 方案的阶段 1、2 已完成。如果先做 macOS，这两个阶段照原样先做。

### M0：原型验证（需要 Mac）

- **内容**：运行桩函数版本；试系统拼音和第三方中文输入法；用 `printOperation` 导出 PDF；用 `NativeView` 播放视频；确认白板能读到中文字体；记录启动时间、空闲 CPU 和内存。
- **涉及文件**：不改产品代码，结果写回本文。
- **验收**：能打开窗口并输入中文；PDF 方案二选一有结论。

### M1：能用的 macOS 版

- **内容**：`src/platform/macos/`：语言、字体、废纸篓、代理、程序查找；卷大小写查询、NFC、元数据保留；红绿灯标题栏；毛玻璃。
- **涉及文件**：`Cargo.toml`、`src/platform/macos/`、`src/platform/path_identity.rs`、`src/storage/`、`src/workspace/chrome/top_bar.rs`、`src/ui/theme.rs`。
- **验收**：打开、编辑、保存正常；访达标签和权限保存后不变；NFC 与 NFD 文件名识别为同一文件；Windows 和 Linux 测试仍通过。

### M2：命令表、快捷键与菜单栏

- **内容**：建立命令表；Cmd 键位和提示文字；菜单栏；关窗、重开、退出；接收系统打开文件的事件。
- **涉及文件**：`src/workspace/editing/keymap.rs`、`src/workspace/chrome/{menu,more_menu,editor_menu,command_palette,shortcuts_drawer}.rs`、`src/whiteboard/session/`、`src/main.rs`、`locales/*.json`。
- **验收**：第 5.1 节没有系统冲突；Windows 键位逐条不变；`⌘Q` 时未保存内容会询问；从访达双击文件能在已有窗口打开。

命令表本身单独一个分支，先在 Windows 上合入并验证，再接 macOS 键位。

### M3：系统集成

- **内容**：拼写、网页格式粘贴、内嵌视频、PDF、MCP、文件关联。
- **涉及文件**：`src/spell.rs`、`src/platform/{macos,unix}/`、`src/platform/clipboard_html.rs`、`src/media/video_player/`、`src/export/printing.rs`、`src/agent/{setup,discovery,host}.rs`。
- **验收**：第 4.2 节各项可用；视频滚动时位置正确，弹出菜单能盖在上面；Claude Code 能读写文档。

### M4：签名与发布（需要账号）

- **内容**：`.app`、图标、`Info.plist`、`.dmg`、签名、公证、更新检查、发布流程、中英文说明。
- **涉及文件**：`packaging/macos/`（新增）、`.github/workflows/release.yml`、`src/platform/updater/`、`README*.md`。
- **验收**：在一台没装过 Plume 的 Mac 上，从浏览器下载后能直接打开，不需要去系统设置放行。

### M5：补齐差距

动图播放、应用内更新、Intel 包、Homebrew、快速查看预览。

---

## 10. 测试与 CI

- 每次手动触发 CI 时，增加 `macos-26` 任务：clippy 和全部测试。发布时在同一系统上构建、签名、公证。
- 增加针对本平台的测试：NFC/NFD 文件名、区分大小写的卷（用磁盘映像创建）、扩展属性保留、套接字路径长度、快捷键冲突检查。
- 手动检查使用现有的 `gpui_kit` 标准输入驱动和窗口截图；后台截图需要屏幕录制授权，能否在后台运行待确认。
- 实机必测：拼音输入与候选框、`⌘` 系列快捷键、外接显示器切换、全屏、注销时恢复稿、从访达打开文件。
- 系统版本：构建目标 12.0，正式测试 macOS 15、26、27。

---

## 11. 待定问题

| # | 问题 | 建议 |
| :---: | :--- | :--- |
| 1 | 先做 Linux 还是 macOS？ | 先做 Linux，平台层按三个系统设计 |
| 2 | 有没有可用的 Apple Silicon Mac？ | 这是 macOS 开工的前提。没有的话先不排期 |
| 3 | 是否愿意每年付 99 美元注册开发者账号？ | 公开发布前需要，M0 到 M3 可以先不买 |
| 4 | 最低系统版本？ | 构建目标 12.0，承诺支持 15、26、27 |
| 5 | 要不要支持 Intel？ | 第一版不做，有人需要再加单独的包 |
| 6 | 关闭窗口后是否保留应用？ | 保留，符合 macOS 习惯，`⌘Q` 才退出 |
| 7 | 是否接受第 5.1 节的新键位？ | 接受大方向，具体键位在 M2 开工前再定稿 |
| 8 | 是否先在 Windows 上重构出命令表？ | 是，它对三个系统都有用；但会改动按键处理的核心代码，需要你同意 |

---

## 12. 本次没有验证的内容

- 在 Mac 上的链接、启动、渲染、输入法、菜单和剪贴板。
- Intel 目标的类型检查。
- `WKWebView` 的分页效果，以及它在 `NativeView` 里滚动、裁切和播放各种格式的表现。
- `NSSpellChecker` 能否在后台线程使用。
- 苹方字体能否被 `cosmic-text` 和 `resvg` 找到，这会影响白板和 Mermaid 里的中文。
- GitHub 的 macOS 虚拟机能否正常启动 Metal 窗口。
