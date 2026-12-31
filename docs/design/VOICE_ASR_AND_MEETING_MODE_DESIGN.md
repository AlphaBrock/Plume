# Plume 端侧语音听写与会议模式（`tinyasr`）实施方案

> 版本基线：Plume v0.7.6（`4433d0e`）· 分支 `feat/voice-asr` · `tinyasr` `main@c2e03f2`（API v10，Apache-2.0）· 调研与原型实测日期 2026-12-31
>
> 状态：**阶段 0 技术原型与阶段 1 编辑器行内听写已完成，阶段 2 会议模式主体已落地，阶段 3 的音视频转文字、演示字幕和白板语音输入已完成**（详见第 7、8 节与实测验收记录）；第 6 节已补充 `CAM++` / `FASTDIAR` / `pyannote` 本机声纹实测数据。
>
> 标注约定：**[已核实]** 表示读过源码、查询过官方接口或在本机实测过；**[推断]** 表示尚未在真实产品 UI 中验证，待对应阶段核实。

---

## 1. 已确认的产品决策

| 决策项 | 已确定方案 |
| :--- | :--- |
| **开发优先级** | **两步走**：阶段 1 先做**普通编辑器内实时语音听写**（WYSIWYG + 源码模式，含文档上下文热词偏置与静默内存回收）→ 阶段 2 再做**会议模式独立页面**（双轨监听 Google Meet / Teams / 腾讯会议等 + 左栏纪要 / 右栏实时逐字稿与原地手工修正） |
| **会议录音留存** | 默认**只实时转写、不保存音频文件**（省磁盘且隐私风险最低）；提供显式开关「同时保存会议录音以支持点击时间戳回放」 |
| **远端多人说话人区分** | 阶段 2 先用双轨区分「我 vs 参会者」（戴耳机且每端一人时可靠，外放与多人共用设备的情况需实测），验证从会议软件界面读取说话人名字，并提供飞书妙记式点选改名/合并/拆分；**声纹分离作为读不到名字时的后备，留到阶段 3（见第 6 节），不阻塞前两期落地** |
| **代码隔离方式** | 全部改动在独立分支 `feat/voice-asr` 下推进，阶段 0 先验证原型再进入 UI 开发 |

---

## 2. 依赖选型与合规核查 `[已核实]`

1. **为什么采用 `vendor/tinyasr/` 而非 `crates.io` 或 Cargo Git 依赖**：
   * `crates.io` 上当前仅发布有 `tinyasr 0.1.0`（2026-12-16），许可证为 **`GPL-3.0-or-later`**，与 Plume 的 `MIT` 许可证冲突，且缺少 v10 API。
   * 上游 GitHub `main` 已于 2026-12-29（`ded454f`）改签为 **Apache-2.0**，但仓库 `models/` 目录直接提交了 38 个语言包（总计约 **2.0 GB**），用 Cargo `git = ...` 会拖垮本地与 CI。
   * 因此沿用 Plume 现有的 `vendor/` 惯例，仅收录上游 `main@c2e03f2` 的纯 Rust 源码至 [`vendor/tinyasr/`](../../vendor/tinyasr/)（**23 个文件，仅 751.2 KB，零外部 Cargo 依赖**），移除无用的 `staticlib` 目标，并在 [`THIRD_PARTY_NOTICES.txt`](../../THIRD_PARTY_NOTICES.txt) 中补充 Apache-2.0 与 Silero VAD（MIT）归属声明。
2. **新增依赖盘点**：
   * `tinyasr`（本地 path）：0 个传递依赖。
   * `windows = "0.62"`：仅新增 WASAPI、进程快照与内存查询特性（`Win32_Media_Audio`、`Win32_Media_KernelStreaming`、`Win32_Media_Multimedia`、`Win32_Devices_FunctionDiscovery`、`Win32_System_Com_StructuredStorage`、`Win32_System_Diagnostics_ToolHelp`、`Win32_System_ProcessStatus`、`Win32_System_Variant`、`Win32_UI_Shell_PropertiesSystem`）。
   * `windows-core = "0.62"`：已在 `Cargo.lock` 中，直接声明仅供 `#[windows::core::implement]` 宏展开（实现 `IActivateAudioInterfaceCompletionHandler` + `IAgileObject`）。
   * `.gz` 模型解压：直接复用 Plume 已有的 `miniz_oxide`（[`src/asr/gzip.rs`](../../src/asr/gzip.rs)），零新增压缩库。
3. **二进制体积增量 `[已核实]`**：
   * 独立编译基线对比（`rustc 1.100.1`、`x86_64-pc-windows-msvc`、`+crt-static`、`strip = true`、`lto = "thin"`）：空程序 `222.5 KB`，完整链接 `tinyasr`（含 `Session`、`Transcription`、`lid::Model` 及全部 x86_64 SIMD 路径）为 `1,628.5 KB`，**裸 exe 净增 ~1.41 MB**（压缩进 Inno Setup 安装包预计增幅约 0.35–0.45 MB `[推断]`）。

---

## 3. 阶段 0 原型实现与真机实测结果 `[已核实]`

### 3.1 阶段 0 已落地代码（不改动主界面）

| 文件 | 职责 |
| :--- | :--- |
| [`vendor/tinyasr/`](../../vendor/tinyasr/) | 上游 Apache-2.0 纯 Rust 推理源码（751.2 KB） |
| [`src/asr/resample.rs`](../../src/asr/resample.rs) | 有状态流式抗混叠 Sinc 重采样器（支持 8k 蓝牙 HFP 上采样、16k 直通、44.1k/48k/96k 下采样）+ `F32/I16/I24/I32` 交错解码与 RMS 电平 |
| [`src/asr/gzip.rs`](../../src/asr/gzip.rs) | 基于 `miniz_oxide` 的 RFC 1952 `.gz` 解压器与 `.part` 原子落盘 |
| [`src/asr/engine.rs`](../../src/asr/engine.rs) | `LoadedAsrModels` 共享只读模型封装、`DocContext` 文档热词注入、`DualTrackMeeting` 双轨共享权重会话、`EchoGate` 外放回声门控 |
| [`src/asr/mod.rs`](../../src/asr/mod.rs) | 模块入口、基础单元测试与阶段 0 真机实测套件（`#[ignore]`） |
| [`src/platform/windows/audio.rs`](../../src/platform/windows/audio.rs) | Windows 原生 WASAPI 设备枚举、常见会议软件进程探测、麦克风采集、Device Loopback、Win10 Build 20348+ / Win11 Process Loopback |
| [`src/platform/windows/memory.rs`](../../src/platform/windows/memory.rs) | 补充 `process_memory_mb()` 读取真实进程 `PrivateUsage` 与 `WorkingSetSize` |

### 3.2 真机实测数据（Surface 笔记本 · Windows 11 · Release 构建 · 4 线程）

测试样本：Windows SAPI 中文女声（Microsoft Huihui）合成的 **27.17 秒**中英混说技术评审语音：
> 原文：「大家好，今天我们来评审 Plume 会议模式的设计方案。我们计划先基于 tinyasr 实现本地离线的中文语音转写，然后再用 WASAPI 进程回环捕获腾讯会议和 Teams 的音频。另外，如果启用了 GPUI 渲染管线和 Markdown 热词偏置，专业术语的识别准确率会高很多。」

测试模型：`zh.tzf.gz`（35.52 MiB → 解压 `zh.tzf` 47.54 MiB，耗时 607 ms）+ `silero_vad.onnx.gz`（1.85 MiB → 解压 2.10 MiB，耗时 38 ms），均存放在仓库外临时目录，**不入库**。

#### A. 加载耗时、吞吐速度与准确率对比

| 测试项 | 耗时 | 实时率 RTF（倍速） | 关键识别效果观察 |
| :--- | ---: | :---: | :--- |
| 模型流式加载（`Models::load_file`） | **720.7 ms** | — | 支持 `["zh-Hans", "zh-Hant"]`，无 AVX2 自动降档判定正常 |
| 离线全上下文（无热词，`beam=4`） | **2.823 s** | **0.104（9.6× 实时）** | 中文标点与 `腾讯会议` / `Teams` / `GPUI` / `Markdown` 全部准确；`Plume` 识别为 `Plum`（注：`tinyasr`/`WASAPI` 因 SAPI 中文语音合成读音畸变） |
| 离线全上下文（**开启文档热词**，`beam=4`） | **2.799 s** | **0.103（9.7× 实时）** | **`Plum` 成功纠偏为 `Plume`**，且无额外耗时开销 |
| 实时流式 `Session`（`low_cpu=false`，`beam=4`） | **14.840 s** | **0.546（1.8× 实时）** | 37 次 `Partial` 实时更新，最终定稿与离线热词版**完全一致**（`Plume`/`Teams`/`GPUI`/`Markdown` 全中） |
| 实时流式 `Session`（`low_cpu=true`） | **11.770 s** | **0.433（2.3× 实时）** | 速度更快，但句中贪婪刷新出现漏词（跳过「捕获腾讯会议和」）；**结论：AVX2+ 设备默认保持 `low_cpu=false`，仅无 AVX2 老 CPU 启用 `low_cpu=true`** |
| 双轨会议并发（`LocalMic` + `RemoteLoopback` 共享单 `Models`） | 同步完成 | — | 两轨独立定稿互不干扰，成功验证单权重共享可行 |

#### B. 真实进程内存加载与回收实测（Windows 原生堆）

| 阶段 | Private Commit | Working Set | 较基线净增（Private） |
| :--- | ---: | ---: | ---: |
| 加载前基线 | 6.4 MB | 12.7 MB | — |
| 加载 `zh.tzf` + `silero_vad.onnx` 后 | **79.3 MB** | 85.7 MB | **+72.8 MB**（低于官方预估的 120 MB） |
| 会议双轨并发（2 个 `Session` 共享 1 个 `Models`） | **88.5 MB** | — | **+82.1 MB**（第 2 条轨道仅多占 **+9.2 MB**） |
| `drop(Models)` + `compact_process_heap()` + `trim_process_working_set()` | **8.8 MB** | **0.2 MB** | **+2.3 MB（96.8% 模型内存立即可回收）** |

#### C. WASAPI 硬件与进程回环真机实测

* `supports_process_loopback = true`（Windows 11，Runtime `RtlGetVersion` 检测 ≥ 20348）。
* 成功枚举本机全部采集设备（2 个）与播放设备（2 个），成功探测运行中的会议浏览器进程（`pid=18256 chrome.exe`）。
* **Device Loopback**（`Surface Omnisonic 扬声器`, 48000 Hz, 2ch, F32）：600 ms 采集 15 块、精确产出 **9,600 样本（16 kHz）**。
* **Process Loopback**（`pid=18256` Chrome 进程树）：Windows 11 **原生接受 `16000 Hz / 1ch / F32` 直接输出**（零软件重采样开销），600 ms 采集 60 块、精确产出 **9,600 样本（16 kHz）**。

#### D. 阶段 0 实机暴露并已修复的两个关键工程坑

1. **`windows 0.62` `PROPVARIANT` 析构对栈地址执行 `CoTaskMemFree` 导致 `0xc0000409` 崩溃**：`PROPVARIANT` 在 `windows 0.62` 中自带 `Drop`（调用 `PropVariantClear`），当 `VT_BLOB` 指向栈上的 `AUDIOCLIENT_ACTIVATION_PARAMS` 时离开作用域会直接触发堆/栈 fast-fail。已用 `ManuallyDrop<PROPVARIANT>` 包裹修复，复测 100% 通过。
2. **WASAPI Device Loopback 在无音频播放时停止推送数据包**：当会议对方完全静音或尚无声音播放时，Windows 音频引擎不会向 Device Loopback 推送任何包（`GetNextPacketSize() == 0`），导致 `tinyasr` 的 VAD 与 EOU 停顿计时器停摆、上一句话无法及时定稿。已在采集循环加入 **40 ms 合成静音推进机制**，确保对方一停说话即可正常触发 EOU 定稿。

> 复现命令：
> ```powershell
> # 1. 常规单元测试（无需模型，秒级完成）
> cargo test asr::
> cargo test platform::windows::audio::
>
> # 2. 阶段 0 真机实测（需在目录内放 zh.tzf.gz、silero_vad.onnx.gz、test_zh_en.wav）
> $env:PLUME_ASR_TEST_DIR = "<模型与测试音频目录>"
> cargo test --release asr::tests::phase0_ -- --ignored --nocapture --test-threads=1
> ```

---

## 4. 阶段 1 设计：普通编辑器内实时语音听写（优先落地）

### 4.1 交互入口与视觉规范（遵循 `DESIGN.md`）

* **触发方式**：不往极简顶栏强塞新图标；提供三条自然入口：
  1. 快捷键（行内听写 `Alt+Shift+V`，会议模式 `Alt+Shift+M`，避开 `Ctrl+Shift+V` 纯文本粘贴、`Ctrl+Shift+H` 主页切换与欧洲键盘 AltGr，并已列入「设置 → 快捷键」）；
  2. `/` 斜杠菜单新增「语音听写」（输入 `/voice` 或 `/语音` 命中）；
  3. 命令面板（`Ctrl+P`）「开始/停止语音听写」。
* **听写中状态条**：复用 `chrome/agent_review_bar.rs` / `overlays/floating_bars.rs` 的底部居中浮动胶囊样式——展示克制的录音指示点、实时麦克风音量微条、当前语种快速切换（如「简体中文 / 繁体中文 / English」）、暂停与停止按钮；遵循单一强调色规范。

### 4.2 模型存储与按需下载管理

* **存储目录**：`%LOCALAPPDATA%\Plume\models\asr\`（避免大体积模型进入 Roaming `%APPDATA%` 漫游同步）。
* **默认引导下载组合**：`zh.tzf.gz`（35.5 MiB，含简繁与中文内嵌英文词）+ `silero_vad.onnx.gz`（1.85 MiB），合计约 **37.4 MiB**；其余语言包（如 `en-ru-uk.tzf.gz` 31.9 MiB、`ja.tzf.gz` 37.0 MiB、`ko.tzf.gz` 36.0 MiB）、`tinylid.bin.gz`（3.7 MiB）和 `tinypar.tpar.gz`（0.7 MiB）在设置页按需勾选下载。
* **下载管线**：
  * 复用 `platform/windows/http.rs`，补充流式写盘版本（写 `.part` 临时文件 + 取消 + 实时进度），校验固定清单的 **SHA-256**（复用 `updater/package.rs` 的 `sha256_hex`），再经 `asr/gzip.rs` 解压为 `.tzf` / `.onnx` 原子重命名。
  * 支持多源回退（HuggingFace `TelegramMessenger/TinyASR` → `hf-mirror.com`）与**本地离线手动导入**（对齐白板手写字体 `install_hand_font_from_path`）。
* **内存生命周期**：
  * 接入 [`workspace/memory.rs`](../../src/workspace/memory.rs) 与 [`memory_lifecycle.rs`](../../src/workspace/substates/memory_lifecycle.rs)：停止听写后保留 120 秒热缓存方便连续口述；超时或在非录音态触发 `WindowMinimize` / `WindowBlur` 时自动 `drop(LoadedAsrModels)` + `compact_process_heap()` + `trim_process_working_set()`，将进程内存压回基线。

### 4.3 编辑器写入机制与并发安全

* **WYSIWYG 模式**：复用 [`workspace/editing/ime.rs`](../../src/workspace/editing/ime.rs) 的组合态思路，维护独立 `DictationAnchor { tab_id, leaf_addr, byte_range, doc_revision }`：
  * 收到 `Event::Partial { open, tail }` 时用 `replace_in_leaf_silent` 原地更新未定稿区间（不产生撤销步骤、不触发 Markdown 快捷语法），渲染层对 `tail` 叠淡色区分；
  * 收到 `Event::Commit(words)` 时固化为正式文本并记为一步撤销，更新 `byte_range` 起点；
  * **并发冲突保护**：若听写期间用户手动点击移走光标、编辑其他块、按 `Ctrl+Z`、切换标签或切源码模式，立即固化当前 `Partial` 并暂停/跟随新光标，确保 `LeafAddr` 永不越界、不损坏撤销栈。
* **源码模式**：同样通过 `source_editor` 光标处增量替换/提交写入。
* **文档上下文热词自动提取**：启动听写时提取当前文档标题（权重 2.0）、所有 H1–H4 标题与 frontmatter `tags`（权重 1.4）、光标所在段落前后各 2 段（权重 1.0）喂给 `DocContext`，实时提升专有名词准确率。

---

## 5. 阶段 2 设计：会议模式独立页面

### 5.1 沉浸式架构与响应式布局

* 在 [`src/workspace/chrome/immersive.rs`](../../src/workspace/chrome/immersive.rs) 增加 `ImmersiveKind::Meeting`：
  * **`os_fullscreen: false`**（与演示模式不同，开会时用户需要与 Google Meet / Teams / 腾讯会议并排半屏显示）；
  * 自动收起侧栏、标签栏、格式栏与状态栏，退出时按偏好完整还原。
* **双栏布局**：
  * **宽屏（≥ 960 px）**：左 55% 为 Plume 原生 Markdown 纪要编辑区（可自由写要点、待办 `- [ ]`、双链、插白板），右 45% 为实时逐字稿卡片流（支持拖拽分割线）。
  * **窄窗/半屏（< 960 px）**：顶部提供 `[ 笔记 | 逐字稿 ]` 分段切换，看笔记时底部保留 1 行紧凑实时字幕条。
* **底部精简控制条**：双通道独立实时音量电平（🎙 我 / 🔊 会议，一眼确认是否抓到会议声音）、音频源切换（自动探测的会议进程 / 系统输出 `eConsole` / `eCommunications` / 仅麦克风）、语种选择、暂停/继续、结束会议。

### 5.2 双轨实时转写 + 原地手工修正

* **双轨监听**：
  * 轨道 1：WASAPI 麦克风（标记「我」）；
  * 轨道 2：Win10 20348+ / Win11 优先 **WASAPI Process Loopback**（按进程树锁定腾讯会议 / Teams / Zoom / 飞书 / Chrome / Edge，天然过滤系统提示音），旧系统或目标进程重启失败时自动降级为 Device Loopback（含 `eConsole` / `eCommunications` 切换）并监听 `IMMNotificationClient` 处理蓝牙 HFP 切换重连。
  * 启用 `EchoGate` 外放串音门控；持续检测到疑似外放串音时顶部温和提示「佩戴耳机可获得更佳人声分离」。当前门控只比较两轨音量，需实测用户小声说话时是否被误静音。
* **说话人名字自动填充（先验证，见 6.1）**：
  * 尝试用 Windows UI Automation 从会议软件界面读取参会者名字与「谁在说话」，按时间对齐到远端轨的发言；
  * 读不到时显示「参会者」，由用户手动改名；用户改过的名字不被自动结果覆盖；
  * 只读取名字与说话状态，不读取聊天内容。
* **手工修正体验（对标飞书妙记 + Granola）**：
  * **滚动锁**：用户上滑回看或点击某条发言进入编辑时自动暂停滚动跟随，底部浮现「回到底部 · N 条新发言」按钮；
  * **原地改错字 + 热词即时学习**：点击任意已定稿发言卡片原地修改，保存后自动提取修正差异词回灌至双轨 `Session::set_context`，后续再提到该术语识别率即刻提升；
  * **说话人快捷管理**：点击说话人徽章可单条改名、批量全局改名（「参会者 → 张工」）、合并同一人，或右键按句拆分；
  * **双向引用**：卡片「← 引用」将发言（含 `[mm:ss]`）插入左侧纪要光标处；卡片「⭐」标为重点供筛选；左侧用户新写的术语每 10 秒增量同步至右侧热词上下文。

### 5.3 纯 `.md` 落盘格式与可选录音

* 会议文档本身是标准 Markdown 文件，用轻量注释划分纪要区与逐字稿区（退出会议模式后完全可读、可搜索、可导出 HTML/PDF/Word）：
  ```markdown
  ---
  type: meeting
  date: 2026-12-31 14:00
  duration: 32:15
  speakers: [我, 张工]
  ---

  # 产品周会

  ## 会议纪要
  - [ ] ...

  <!-- plume:transcript:start -->
  ## 会议逐字稿

  > **[00:15:02] 张工**：……
  >
  > **[00:15:18] 我**：……
  <!-- plume:transcript:end -->
  ```
* **录音保存策略（已确认）**：默认**不保存音频**；若用户在会议开始前打开「同时保存会议录音」开关，则将混音/双轨 PCM 流式压缩写入 `~/Videos/Plume/YYYY/MM/DD/`（复用媒体库归档规则）并在文档头部挂标准 `<audio>` 卡片，会后点击逐字稿 `[mm:ss]` 时间戳即可跳转播放校对。
* **会后 AI 纪要整理**：不内置云端 LLM API，直接联动 Plume 已有 **MCP 服务 + 红绿差异审阅面板**——外部 AI（Claude Code / Codex / Antigravity）读取这份同时包含「人工核心锚点 + 完整逐字稿」的 `.md`，就地整理成结构化纪要与 Action Items，用户逐处确认保留。

---

## 6. 远端多人说话人区分：路线与轻量开源模型调研

双轨采集能把「我」与「远端会议音频」分开，但有两个前提：用户戴耳机，且每端只有一个人说话。外放会让对方的声音串进麦克风；`EchoGate` 目前只比较两轨音量，用户小声说话时也可能被误静音。这两点在阶段 2 要实测。

远端有 **3–10 位发言人**共用一条系统音频轨时，`tinyasr` 本身分不出是谁在说话。可选的路线有两条：从会议软件界面读取说话人名字（6.1），或用声纹模型区分（6.2 起）。**建议先试前者，后者作为读不到名字时的后备。**

> 本章的模型体积、许可证与访问门槛来自 HuggingFace API 和 ModelScope 模型页，代码结论来自阅读源码，核查日期 2026-12-31。CAM++、FASTDIAR 与 pyannote segmentation-3.0 已在本机跑过（结果见 6.3），其余模型尚未实际运行。

### 6.1 优先验证：从会议软件界面读取说话人名字

* **业内先例 `[已核实]`**：Granola 在 Windows 与 macOS 上支持 Google Meet、Zoom 桌面版和 Teams 桌面版的真实姓名标注，做法是[读取会议软件界面里的参会者名字和「谁在说话」](https://docs.granola.ai/help-center/taking-notes/speaker-attribution.md)；读不到时退回「我 / 对方」。Windows 上不需要额外授权，Google Meet 需使用 Chrome，或在 Chrome / Edge / Arc / Brave 中安装它的扩展。
* **对 Plume 的做法 `[推断]`**：用 Windows UI Automation 读取会议窗口，得到「时间段 → 名字」，再与远端轨的词级时间戳对齐。
* **优点**：直接得到「张工」而不是「参会者 1」，不下载模型，几乎不占算力。
* **局限**：
  * 依赖会议软件的界面结构，对方改版后可能失效，必须能自动退回「参会者」。
  * 多人共用一台会议室设备时，只能读到设备名。
  * 腾讯会议、飞书是否暴露这些信息未知，需逐个实测。
* **验证任务（阶段 2 开工时先做）**：对腾讯会议、Teams、Zoom、飞书、Chrome 里的 Google Meet 各开一场测试会议，记录能否读到参会者名单、能否读到当前说话人、切换延迟，以及窗口最小化或被遮挡时是否仍可读。

### 6.2 候选模型横向对比 `[已核实]`

| 路线 | 代表模型（HuggingFace 仓库） | 单文件体积 | 许可证 | 能力 | 对 Plume 的评价 |
| :--- | :--- | :---: | :---: | :--- | :--- |
| **A：声纹嵌入 + 聚类（首选）** | `csukuangfj/speaker-embedding-models` 中的 `3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx`（3D-Speaker **CAM++ 中英双语**） | FP32 **26.97 MiB**<br>（INT8 约 7–8 MiB `[推断]`） | **Apache-2.0**（以 [ModelScope 原始页](https://modelscope.cn/models/iic/speech_campplus_sv_zh_en_16k-common_advanced)为准，该 HF 仓库未标许可证） | 不限人数；192 维声纹 | **⭐ 最契合**：7.2M 参数，中英双语训练，结构简单；本机实测最准、最省 CPU（见 6.3） |
| **A（现成 Q8 全套）** | `Younicorn/pyannote-speaker-diarization-community-1-ONNX`（`embedding_model_q8.onnx` + `segmentation_model_q8.onnx`） | 6.43 + 1.48 = **7.91 MiB** | **CC-BY-4.0** | 分割 + 嵌入 + 聚类，支持重叠说话 | 体积最小的全套方案，可作对照；量化后的精度未见公布 |
| **A（仅分割）** | `onnx-community/pyannote-segmentation-3.0`（`model_int8.onnx`） | INT8 **1.47 MiB**<br>FP32 5.71 MiB | **MIT** | 10 秒窗口内最多 3 人，检测切换点与重叠 | 可与 CAM++ 组合；含 LSTM，需另写一套推理。实测没有明显提升，CPU 却高出十倍以上，首版不用 |
| **A（其他 WeSpeaker）** | `Wespeaker/wespeaker-voxceleb-campplus`<br>`Wespeaker/wespeaker-cnceleb-resnet34` | 27.94 MiB<br>25.30 MiB（FP32） | **Apache-2.0** | 前者偏英文，后者面向中文 | 可作对照 |
| **A（流式一体）** | [`microsoft/fastdiar`](https://github.com/microsoft/fastdiar) small / medium / large（PyTorch 权重） | **10.12 / 18.71 / 40.66 MiB** | **MIT** | 不限人数；每 80 毫秒一个声纹，自带在线聚类，延迟 960 毫秒；同一时刻只标一人 | 体积最小，但实测会合并相近的声音，不作首选 |
| **B：端到端流式** | `onnx-community/Nemotron-3-Diarization-ONNX`（`model_q4f16.onnx` + `.onnx_data`） | Q4F16 **70.08 MiB**<br>FP16 190.40 MiB | `openmdw-1.1`（模型卡注明可商用） | **最多 8 人**，延迟 0.32–30.4 秒，直接处理重叠说话 | 1 亿参数，算力与体积都高；可作可选的高精度档，不适合默认使用 |
| **B（上一代）** | `handy-computer/diar_streaming_sortformer_4spk-v2.1-gguf` | Q8_0 **132.86 MiB** | NVIDIA Open Model License | 最多 4 人 | 体积更大、人数更少、准确率更低，已被 Nemotron 3 取代 |

> `funasr/campplus` 收录的是**中文版** CAM++ 的 PyTorch 权重（`campplus_cn_common.bin`），不是中英双语版，不能与上表首行混用。

### 6.3 准确率：公开数据与本机实测 `[已核实]`

#### 公开数据

说话人错误率（DER，%），越低越好，均为各项目自报：

| 方案 | AISHELL-4 | AliMeeting 远场 | AMI 远场（SDM） |
| :--- | ---: | ---: | ---: |
| [3D-Speaker 完整流程](https://github.com/modelscope/3D-Speaker) | 10.30 | 19.73 | 21.76 |
| [pyannote community-1](https://github.com/pyannote/pyannote-audio) | 11.7 | 20.3 | 19.9 |
| [Nemotron 3 Diarization](https://huggingface.co/nvidia/Nemotron-3-Diarization)（延迟 30.4 秒 → 0.32 秒） | 未公布 | 10.47 → 11.60 | 11.14 → 12.95 |

* Nemotron 在 AliMeeting 与 AMI 上使用重新对齐的标注，模型卡明确说明**不能与其他标注下的结果直接比较**。
* 3D-Speaker 的数字对应它的完整流程，页面没有注明用的是哪个声纹模型，不能当作 CAM++ 的成绩。
* 这些都是会议室录音，且前两行是离线处理。线上会议有编解码压缩和降噪，实时处理也更难，**选型必须以自测为准**。
* CAM++ 中英双语版自报的声纹验证等错误率：CN-Celeb 5.98%，VoxCeleb-O 1.16%。这是「两段话是否同一人」的指标，与 DER 不是一回事。

#### 本机实测（2026-12-31）

**素材**：

* 合成的三人中文会议，约 110 秒，用 Windows 自带的两个女声和一个男声生成，标注准确；分干净、加噪音（信噪比 10 dB）、抢话三版。
* 真人四人中文录音，57 秒，没有人工标注，只能看识别出几个人。

**准确率**：DER（%）不计抢话片段和换人前后 0.25 秒。CAM++ 与 FASTDIAR 都是边听边判，不回头改标签。

| 方案 | 干净 | 加噪音 | 抢话 | 真人四人识别出 |
| :--- | ---: | ---: | ---: | ---: |
| **CAM++**（参数见 6.5） | **0.2** | **0.2** | **1.1** | **4 人** |
| FASTDIAR small（默认参数） | 28.0 | 28.9 | 28.0 | 4 人 |
| FASTDIAR medium（默认参数） | 28.0 | 28.5 | 27.7 | 5 人 |
| FASTDIAR large（默认参数） | 28.0 | 28.4 | 未按此口径计算 | 5 人 |

* **FASTDIAR 的错误集中在一处**：把两个相近的女声当成一个人。调高聚类阈值后，small（0.6）和 medium（0.7）在干净版和抢话版上能分开，但真人录音会被拆成 7 人和 9 人，small 在加噪音版上的 DER 仍有 22.4；试过的阈值里没有一个能同时适用。
* **CAM++ 的阈值范围很窄**：0.45 时，加噪音版会合并两个女声；0.55 时，真人录音会分出 6 人。
* **pyannote 分割 + CAM++**（离线聚类）：三版合成会议与只用 CAM++ 的离线结果接近，没有明显优势。

**开销**：i7-1255U，单线程，用 Python 版推理测得，改成纯 Rust 后会有变化。CPU 为处理时间与音频时长之比。

| 方案 | CPU | 加载模型增加的内存 |
| :--- | ---: | ---: |
| **CAM++**（含语音检测与特征提取） | **0.03** | 46 MB |
| FASTDIAR small / medium | 0.06 / 0.12 | 38 / 72 MB |
| FASTDIAR large | 0.24–0.47 | 140 MB |
| pyannote 分割 INT8 + CAM++ | 0.37–0.74 | 约 50 MB |

**与双轨识别同时运行**：`tinyasr` 用 4 线程实时处理两轨，另一进程跑说话人检测，各测一次。

| 组合 | 识别平均延迟 | 延迟超过 0.5 秒的比例 |
| :--- | ---: | ---: |
| 只跑双轨识别 | 0.13 秒 | 4% |
| 双轨识别 + **CAM++** | 0.16 秒 | 7% |
| 双轨识别 + FASTDIAR medium | 0.48 秒 | 40%（期间可能有其他编译任务，数字偏高） |

只跑双轨识别时，1 线程和 2 线程的平均延迟分别是 1.17 秒和 0.24 秒，因此保留 4 线程。

**这些结果不能说明的**：

* 合成语音比真实会议简单得多，0.2% 不代表实际水平；阈值也是在同一批素材上挑出来的。
* 没有测 5 人以上、长会议、线上会议的编解码压缩，也没有测两轨长时间同时说话。
* CAM++ 只测了 FP32，INT8 的准确率和速度未知。

### 6.4 纯 Rust 推理的可行性与工作量

引入 ONNX Runtime 会额外带来约 20–30 MB 的 `onnxruntime.dll` `[推断]`，因此仍倾向沿用 `tinyasr` 手写推理的思路。CAM++ 由 Conv2d、Conv1d、BatchNorm、ReLU、Sigmoid 和统计池化组成，可以手写，但**不能直接复用 `tinyasr` 的现成代码**：

| 项目 | `tinyasr` 现状 | CAM++ 需要 | 处理 |
| :--- | :--- | :--- | :--- |
| Mel 频率上限 | 7600 Hz | 8000 Hz（3D-Speaker 官方代码的默认值） | 滤波器组参数化 |
| 首尾帧 | `snip_edges = false`，边缘镜像 | `snip_edges = true` | 帧起点相差 120 个样本，需另行切帧 |
| 特征归一化 | 无 | 按整段减去均值 | 提取声纹前补做 |
| 模块可见性 | `fbank`、`onnx`、`kernels` 均为私有模块 | 需从外部调用 | 改动 `vendor/tinyasr`，并记录与上游的差异 |
| 二维卷积 | 只服务自身前端：3×3，输入通道限 1/8/32，时间方向不补零 | 时间方向补零、1×1 残差捷径 | 另写通用版本 |

* 相同之处：80 维、25 ms 窗、10 ms 步长、Povey 窗、预加重 0.97、频率下限 20 Hz、不加抖动。
* 特征差异的影响已初步测过：按 `tinyasr` 的频率上限和切帧方式提取特征，声纹与官方做法的平均余弦相似度只有 0.89（最低 0.59）；合成会议的 DER 为 0.2 / 0.2 / 1.6，真人录音多分出一个不足 1 秒的说话人。差距虽小，仍应按官方特征实现，避免压缩本就很窄的阈值范围。
* 原估的 350–450 行偏乐观，未计入 vendor 改动、INT8 量化工具和聚类 `[推断]`。
* 验收方式：同一段音频，Rust 输出与官方实现输出的声纹余弦相似度 ≥ 0.999；INT8 版另测 DER 的下降幅度。

### 6.5 实时聚类要定好的规则

1. **切窗**：不能只按停顿切句，抢话时一句里可能有两个人。起步参数用 **2.0 秒窗口、1.0 秒步长**；3D-Speaker 的 1.5 秒窗口、0.75 秒步长在实测中找不到适用于全部素材的阈值。再用 `tinyasr` 的词级时间戳（`Word.start` / `Word.end`）把文字分给各人。
2. **归类**：与各说话人的平均声纹比较余弦相似度，**起步阈值 0.5**，低于它就新建说话人。阈值要做成可调的内部参数，并用真实会议重新标定。
3. **短句**：「嗯」「对」这类短于约 1.5 秒的发言，声纹不可靠，标为「待定」或沿用上下文，不强行新建说话人。实测中，不足 1 秒的片段不新建说话人，也不更新平均声纹；不足 0.25 秒的直接沿用上一位。
4. **标签稳定**：实时聚类会改判。只允许在最近一小段时间内修改标签，更早的保持不变，避免用户看到历史记录跳动。
5. **手动优先**：用户改过名、合并或拆分过的发言一律锁定，实时改判和会后重排都不得覆盖。
6. **会后重排**：结束后可对全部声纹做一次离线聚类，只调整未锁定的发言，并允许撤销。
7. **重叠说话**：首版不处理，只标出「多人同时发言」。需要时再接入分割模型或 Nemotron。

### 6.6 隐私

* 声纹属于生物识别信息。默认只保存在内存中，会议结束即删除，不写入 `.md`，也不写入缓存。
* 「跨会议记住某个人」必须是单独的开关，默认关闭，并提供查看与删除入口。
* 从会议软件读取名字时，只读取参会者名字与说话状态，不读取聊天内容。

### 6.7 推荐的推进顺序

1. **阶段 2**：双轨区分 + 验证从会议软件读取名字 + 手动改名、合并、拆分。不加载声纹模型。
2. **阶段 3 开工前的选型测试**：用几段取得参会者同意的真实中文线上会议录音（含 2–4 人与 5 人以上、抢话、会议室共用设备），人工标注后重新标定 CAM++ 的阈值，并与 pyannote community-1、Nemotron 3 对比 DER、人数判断、CPU 占用和内存。测试阶段可以直接用官方 Python 实现，不必先写 Rust。
3. **阶段 3**：选型达标后再实现纯 Rust 推理与在线聚类。首选 CAM++（本机初测结果见 6.3）；若它在 5 人以上或抢话场景明显落后，再考虑把 Nemotron 3 作为按需下载的高精度档。
4. **更远期**：重叠说话的处理与跨会议声纹记忆。

---

## 7. 总体分期路线图与验收标准

| 阶段 | 核心范围 | 关键验收指标 | 状态 |
| :--- | :--- | :--- | :---: |
| **阶段 0：原型验证** | `vendor/tinyasr` 接入、WASAPI 双轨（含 Process Loopback）、有状态重采样、真机中英混说 + 热词 + 内存回收验证 | 单元测试全绿；Release 实测 RTF < 0.6、双轨共享权重增量 < 15 MB、卸载回收 > 90% | **✅ 已完成** |
| **阶段 1：编辑器行内实时听写** | `%LOCALAPPDATA%\Plume\models\asr\` 模型管理器（WinHTTP 流式下载 + SHA-256 + 镜像/手动导入）+ 底部浮动听写条 + WYSIWYG/源码组合态写入 + 文档热词偏置 + 静默内存自动卸载 + 快捷键与设置页 | 听写不掉帧（120fps+）、手动移光标/Undo 零崩溃、闲置卸载后 Private 内存回落至基线 +5 MB 内 | **✅ 已完成** |
| **阶段 2：会议模式独立页面** | `ImmersiveKind::Meeting` 响应式双栏（左纪要 / 右逐字稿）+ WASAPI 双轨自动监听（含蓝牙 HFP 断流重连与外放回声门控）+ 原地手工修正与修正词热词回灌 + 说话人单条/批量改名/合并/拆分 + 纯 `.md` 分区落盘 + 可选录音开关（默认关闭）与时间戳回放 + `<audio>` 内联卡片支持 | 宽屏/窄屏自适应布局、双轨实模型启动、手工修正/改名/拆分合并/引用/`Ctrl+S` 落盘通过自动化验证；待真实线上会议补充：6.1 各会议软件 UIA 姓名读取矩阵、外放/小声场景 `EchoGate` 阈值与 30 分钟长稳压测 | **✅ 主体已落地** |
| **阶段 3：扩展能力与跨平台对齐** | `<audio>`/`<video>` 卡片一键转文字（方案见第 8 节；Media Foundation `IMFSourceReader` + `ffmpeg` 回退）+ `tinylid` 语种自动检测 + `tinypar` 自动分段 + 远端多人声纹区分（可选：CAM++ 已通过本机初测，先按 6.7 用真实会议录音复测，达标后再写纯 Rust 推理）+ `platform::audio` 对齐 R20/R21 | 1 小时录音转录音频内存稳定 < 5 MB；无 ffmpeg 机器可直转 MP3/M4A/MP4/WAV/FLAC；声纹选型有自测的 DER、人数判断、CPU 与内存对比 | 音视频转文字、演示字幕、白板语音输入 ✅（见 8.12）；其余 ⏳ |

> **阶段 1 实测验收记录**（`feat/voice-asr`）：
> - 全量单元测试 `1170 passed / 0 failed`（含 `asr::models` 魔数/SHA-256/镜像校验、`workspace::substates::asr` 锚点漂移校验、`workspace::ops::asr_ops` 文档上下文热词提取、`ui::i18n` 中英键值对齐及 `shortcuts_drawer` 快捷键全覆盖），集成测试 `mcp_stdio` 通过，`cargo clippy --all-targets` 改动文件零警告。
> - 通过 `gpui_kit::driver` 在后台隔离环境（独立 `APPDATA`/`LOCALAPPDATA`/`USERNAME`、`foreground off`）完成双链路 UI 验证：
>   - **无本地模型链路**：编辑器 `Alt+Shift+V` → 弹出底部缺模型胶囊（`立即下载` / `前往设置`）→ 跳转「设置 → 语音输入」验证语种、麦克风、上下文热词开关、三模型下载/导入/打开目录/返回编辑器按钮 → 返回编辑器 `Esc` 关闭胶囊，正常退出（`ExitCode: 0`）。
>   - **已安装 `zh.tzf` + `silero_vad.onnx` 链路**：编辑器 `Alt+Shift+V` → 后台 `plume-asr-worker` 加载实模型并启动 WASAPI 麦克风进入聆听态（`简体中文` 语种切换、`暂停听写`、`停止听写` 正常渲染，零错误）→ 点击暂停、停止干净收起胶囊 → 进入设置页核验 VAD/中文模型显示「移除」、英文模型显示「一键下载」，正常退出（`ExitCode: 0`）。
>
> **阶段 2 实测验收记录**（`feat/voice-asr`）：
> - 顺带排查并根治 Windows 并发 COM MTA 竞态与 `PROPVARIANT` 重复 `PropVariantClear` 问题（在 `ComGuard::init_mta()` 引入 `CoIncrementMTAUsage()` 保持进程 MTA 稳定常驻），`platform::windows::` 连续 5 轮并发压测全部通过。
> - 全量单元测试 `1176 passed / 0 failed`（新增 `asr::wav` 流式写入与按秒跳转读取、`workspace::meeting::format` 纯 `.md` 幂等回读/合并与 `<audio>` 识别、修正词热词提取、按句拆分、`workspace::meeting::state` 单条/批量改名与合并拆分等测试），`cargo clippy --all-targets` 新增与改动文件零警告。
> - 通过 `gpui_kit::driver` 在后台隔离环境完成三套端到端 UI 验证（均 `ExitCode: 0`）：
>   - **宽屏双栏与手工修正（`1280×800`）**：`Alt+Shift+M` 进入会议页，自动回读已有 `<!-- plume:transcript:start/end -->` 条目，完成原地编辑/说话人改名面板/标星筛选/按句拆分与合并/引用插入左栏纪要/`Ctrl+S` 落盘与结束会议，核验磁盘 `.md` 完整输出 YAML frontmatter、手写纪要、引用块与逐字稿分区；默认「保存录音」开关为 `false`。
>   - **窄窗半屏响应式（`840×800`）**：`< 960 px` 自动隐藏分割线，顶部切换为 `[ 笔记 | 逐字稿 ]` 分段标签并可自由来回切换。
>   - **实模型双轨监听（预置 `zh.tzf` + `silero_vad.onnx`）**：进入会议模式后自动加载单份共享权重并识别锁定运行中的 `Google Chrome (Google Meet / Web)` 进程回环 + 本地麦克风进入双轨监听，暂停、停止、退出及设置页「会议模式默认保存录音」开关均验证通过。
> - **待真实多方会议补测项**：6.1 各会议软件（腾讯会议 / Teams / Zoom / 飞书 / Chrome Google Meet）UI Automation 参会者姓名与说话状态读取实测表（当前安全退回「参会者」+ 一键批量改名）、外放与小声说话场景 `EchoGate` 实测微调及 30 分钟长会稳定性实测。

---

## 8. 阶段 3 第一步设计：音视频转文字

> 状态：**8.8 的第 1–6 步已完成**，验收结果见 8.12。标 `[推断]` 的内容还没有实测。

### 8.1 做什么、不做什么

在文档里的录音或视频卡片上点「转成文字」，离线识别整段声音，把带时间戳的文字写进当前文档。

首版不做：

* 网络地址的音视频（按钮不显示，先下载到本地再转）；
* 区分说话人（见第 6 节）；
* 自动判断语种和模型自动分段（放在下一步，见 8.8）；
* 点普通文档里的时间戳跳转播放。

### 8.2 交互

* **入口**：卡片标题栏加一个图标按钮，右键菜单加一项，文字都是「转成文字」。
* **进行中**：卡片下沿显示一条细进度线，旁边是百分比、预计剩余时间和取消按钮。文档可以照常编辑，也可以切到别的标签。
* **语种**：用设置里的「语音输入」语种，进度旁标明，选错时能及时取消。
* **缺模型**：沿用听写的下载提示，下载完自动开始。
* **一次只转一个**：转写期间，其他卡片的按钮置灰并说明原因。

### 8.3 结果写在哪里

普通文档写在卡片正下方，是普通段落，没有特殊标记，导出和搜索都不受影响：

```markdown
<audio src="interview.m4a" controls></audio>

**[00:00]** 我们先看第一季度的销售数据。第二个议题是新产品的发布时间。

**[00:21]** 今天下午 3 点开会，讨论一下明年的工作计划。
```

| 情况 | 处理 |
| :--- | :--- |
| **写入时机** | 全部转完后一次写入，算一步撤销。中途不写，避免和用户的编辑冲突 |
| **分段** | 停顿 2 秒以上，或一段超过约 150 字且到了句末时，另起一段 |
| **重复转写** | 不覆盖旧结果，因为用户可能已经改过；新结果插在卡片下方，旧的由用户删除 |
| **会议文档** | 写到文末的「录音转写」标题下，**不改动已有逐字稿** |
| **转写时卡片被删** | 写到文末 |
| **关闭标签页** | 取消任务，不写入 |
| **取消或出错** | 文档保持不变，出错时提示原因 |

会议文档不直接替换逐字稿，有两个原因：逐字稿里有用户改过的字和名字；会议录音是「我」和「参会者」混在一起的单声道文件，重新转写分不出谁在说话。

### 8.4 声音解码

按顺序尝试两种方式，都不行时提示「无法读取这个文件的声音」：

1. **Media Foundation**（`IMFSourceReader`）：Windows 自带，解出浮点 PCM，再用现有的 `decode_interleaved_to_mono` 和 `StreamResampler` 转成 16 kHz 单声道。多条音轨时取第一条。
2. **ffmpeg**：仅当用户已安装时使用，从管道读 16 kHz 单声道 PCM。复用 `video_player` 里不弹窗口的启动方式，取消时结束子进程。

| 格式 | 是否需要 ffmpeg |
| :--- | :--- |
| WAV、MP3、M4A/AAC、MP4、WMA | 不需要，已实测（[微软文档](https://learn.microsoft.com/en-us/windows/win32/medfound/supported-media-formats-in-media-foundation)） |
| FLAC | Windows 10 起不需要，已实测（[微软文档](https://learn.microsoft.com/en-us/windows/win32/medfound/audio-subtype-guids)） |
| OGG、Opus、MKV、WebM | 视系统而定，需逐个实测 `[推断]` |

两个容易踩的坑：

* **Windows N 版默认没有 Media Foundation。** 如果直接链接 `mfplat.dll` 和 `mfreadwrite.dll`，Plume 在这些系统上可能无法启动 `[推断]`。因此必须在用到时才动态加载，加载不到就改用 ffmpeg。
* **解码中途格式可能改变**（例如 HE-AAC 的采样率）。收到格式变化标志时，要重新读取格式并重建重采样器。

### 8.5 后台任务与内存

* 新增 `src/asr/transcribe_service.rs`，结构与听写、会议服务一致：独立低优先级线程，用事件通知界面。
* 解码一小块、喂一小块、取一次结果，**不把整段音频读进内存**。`tinyasr::Transcription` 会丢弃已处理的音频，窗口约 2–3 MB。
* 开始前让空闲的听写、会议服务先释放模型，避免内存里有两份约 73 MB 的权重。
* **听写和会议优先**：它们开始时，转写在当前一小段（最长 20 秒音频）处理完后暂停，并释放模型；结束后从原位置继续。转写线程保留已完成的结果，以及还没转的那一小段声音（最多约 30 秒），恢复时从这段的开头接着转，因此衔接处不会重复或漏字。
* 转写完立即释放模型，不保留 120 秒。
* 热词沿用文档上下文（标题、小标题、卡片附近段落），受同一个设置开关控制。

### 8.6 改动范围

| 文件 | 改动 |
| :--- | :--- |
| `src/asr/transcribe_service.rs`（新） | 后台任务、进度、取消、暂停与继续 |
| `src/asr/decode.rs`（新） | 选解码方式（系统或 ffmpeg）、重采样、补静音 |
| `src/platform/windows/media_decode.rs`（新） | Media Foundation 动态加载与解码 |
| `src/workspace/ops/transcribe_ops.rs`（新） | 启动、取消、让位，把结果写进对应标签页 |
| `src/workspace/present/captions.rs`（新） | 演示字幕的排版与显示 |
| `src/whiteboard/session/voice.rs`（新） | 白板里把识别结果写到正在输入的地方 |
| `src/workspace/ops/asr_ops.rs`、`substates/asr.rs` | 听写结果按去处分发，离开界面时停止 |
| `src/workspace/editor_view/media_cards/video.rs`、`chrome/editor_menu.rs` | 按钮、进度条、右键菜单 |
| `Cargo.toml` | `windows` 增加 `Win32_Media_MediaFoundation` 特性，不增加新依赖 |

### 8.7 验收

* 不装 ffmpeg 时，MP3、M4A、MP4、WAV、FLAC 各转一份，文字正确，时间戳误差不超过 1 秒。
* 1 小时录音：音频占用的内存稳定在 5 MB 以内，记录实际耗时（阶段 0 短音频实测约为 10 倍速）。
* 转写时编辑文档、切标签、删除卡片、关闭标签、取消、撤销，结果都符合 8.3。
* 转写途中开始会议或听写：会议不丢字，结束后转写能继续，衔接处不重复、不漏字。
* 没有音轨的视频、损坏的文件、被占用的文件都有提示，不崩溃。
* 模拟缺少 Media Foundation：程序能正常启动，并改用 ffmpeg 或给出提示。

### 8.8 实施顺序

1. **解码**：先写 Media Foundation 解码和各格式测试，确认上面标 `[推断]` 的内容。
2. **后台任务**：转写、进度、取消、内存测试。
3. **界面与写入**：按钮、进度、写进文档。
4. **演示模式实时字幕**（见 8.9）。
5. **白板文字语音输入**（见 8.10）。
6. **让位给听写和会议**：暂停与继续，字幕和白板听写也算在内。
7. **之后单独做**：语种自动判断（`tinylid`，3.7 MiB）和模型自动分段（`tinypar`，0.7 MiB）。引擎已支持，需要接入下载和设置。

### 8.9 演示模式实时字幕

放映时把演讲者说的话实时显示在屏幕底部。

* **开关**：左下角工具栏加一个字幕按钮，快捷键 `C`，再按一次关闭。每次放映默认关闭。
* **版面**：开启后底部留出一条字幕区，幻灯片在剩下的高度里重新缩放，内容不会被字幕挡住；关闭后恢复原样。工具栏和页码留在两角，字幕在中间。
* **显示**：最多两行，字号随屏幕缩放。一句没说完时接着往后写，说完后下一段另起一行，旧的往上走；刚识别出、还可能改的几个字颜色较淡。
* **只显示，不保存**：字幕不写入文档，结束放映就丢弃。
* **声音**：只听麦克风，语种和麦克风用「语音输入」设置，热词取自当前文档。
* **没有模型或麦克风打不开**：在字幕区显示原因和处理按钮。
* 翻页、画笔、激光笔照常使用；退出放映时自动停止。

### 8.10 白板文字语音输入

白板里能打字的地方都可以口述，用法和编辑器听写一致，快捷键同为 `Alt+Shift+V`。

| 位置 | 行为 |
| :--- | :--- |
| **文字、便签、形状和箭头里的字、画框名称** | 边说边写在光标处，说完一句后定稿 |
| **评论和回复** | 说完一句写入一句，浮条里预览正在说的内容 |
| **没有在输入文字时** | 在画布中间新建一个文字再开始 |

* **入口**：左下角工具条加一个麦克风按钮，另有快捷键。底部浮条与编辑器相同，可以换语种、暂停和停止。
* **移动光标或改字**：已写出的留在原处，之后的写到新光标处。
* **结束输入时**（点到别处、换到另一个文字或评论、按 Esc、关闭白板）：听写停止，已识别的文字保留。只有在评论框里按 Esc 会连同没发出的内容一起丢弃，和手动输入一致。
* 查找框和色号等数值框不支持：识别结果带标点，会影响搜索和取值。

### 8.11 听写服务怎么共用

编辑器、白板、字幕共用同一个听写服务和同一份模型，同一时间只有一处在用。识别结果按「去处」（文档、白板、字幕）分发；离开对应界面时自动停止，麦克风不会留在后台。

### 8.12 验收记录

用后台界面驱动在独立配置下实测，声音由音箱播放、麦克风收录；转写用合成语音文件。

* **单元测试**：1205 通过，0 失败；`cargo clippy --all-targets` 没有新警告。
* **格式**：没有装 ffmpeg 的机器上，MP3、M4A、FLAC、WAV、WMA、MP4 都能转；损坏的文件、没有音轨的视频有对应提示。
* **写入**：转写时编辑正文、切标签、切到源码模式、删除卡片、关闭标签、取消、撤销，结果都符合 8.3；会议文档写在「录音转写」一节，逐字稿不变。
* **让位**：听写、演示字幕、会议开始后转写暂停，结束后接着转，没有重复或漏字。
* **1 小时录音**：约 6 分 10 秒转完（约 10 倍速），内容完整。整个程序的内存从 89 MB 升到 150–200 MB（含约 73 MB 的模型），来回波动但不随时长增长，转完回到 89 MB。没有单独测出音频占用的部分，8.7 的 5 MB 指标不能直接确认。
* **演示字幕**：开关、画笔标注跟随、缺模型提示、浅色与深色正常，退出后文档不变。
* **白板**：文字、便签、形状、箭头标签、画框名称、评论都能口述；移动光标、换到别处、说到一半关闭白板时，已识别的文字都在。

还没有验证：

* ffmpeg 回退，以及 OGG、Opus、MKV、WebM（测试机没有装 ffmpeg）；
* 缺少 Media Foundation 的 Windows N 版（只确认了程序没有直接链接 `mf*.dll`）；
* 真人录音的识别准确率。

---

## 9. 识别准确率：现状与测试计划

### 9.1 目前知道什么

**到阶段 2 完成时，还没有系统测过识别准确率。** 此前的验收只核对了少量句子和流程。

| 来源 | 测试内容 | 中文字错率 |
| :--- | :--- | ---: |
| `tinyasr` 作者公布 | FLEURS（朗读） | 10.0% |
| `tinyasr` 作者公布 | Common Voice 17（志愿者朗读） | 13.1% |
| 本机初测（2026-12-31） | 8 句合成语音，118 字，直接送入模型 | 0% |

本机初测把同一段录音做成干净、加白噪音（信噪比 10 dB 和 5 dB）三版，每版分别用离线、听写、会议三种识别参数，九次都是 0 错。**这个结果只说明流程没有丢字**：样本太少，合成语音也远比真人开会清晰，不能当作实际准确率。

经扬声器播放、再由麦克风收音的实机测试中，已经见到过错误，例如把「明年的工作计划」识别成「明年的工作量」（当时麦克风在句中被断开），以及外放串音产生的「我想。」。这些没有统计成数字。

### 9.2 测试计划

* **素材**：
  * 公开的真实中文会议录音 [AISHELL-4](https://openslr.org/111/)（每场 4–8 人，有人工标注，CC BY-SA 4.0），从测试集里取约 1 小时。它是远场麦克风阵列录音，比线上会议更难。
  * 用户自己的线上会议录音，需参会者同意，人工校对约 20 分钟。
  * 素材只放在本机，不进仓库。
* **对比**：同一段音频分别用离线、听写、会议三种参数，热词开和关各跑一次。
* **指标**：字错率，并分开统计错字、漏字、多字；专有名词命中率；每句话定稿的延迟。计算前统一去掉标点并统一数字写法。
* **会议专项**：外放和戴耳机各测一次，单独统计串音造成的多字，以及 `EchoGate` 误静音造成的漏字。
* **目标**：先测出基线，再定数值目标。会议参数比离线参数差 3 个百分点以上时，先查实时识别流程。
* **落地方式**：做成手动运行的测试，读取一个目录里的音频和标准文本，输出上述指标，以后换模型或改参数时重跑。
