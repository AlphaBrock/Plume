# Plume AI 工具接入（MCP）设计方案

> 版本基线：Plume v0.5.2 之后的 main（Rust 2024 + gpui-kit 1.0 + 官方 GPUI 0.3.0 后端，目标平台 Windows 10/11 及 Windows Server 2016+）
>
> 状态：**第一期（MCP）已实现；第二期（ACP 对话，第 13 节）已接入 Claude Code**。对应路线图 [ROADMAP.md](../ROADMAP.md) 中的 R3（第一期）和 R19（第二期 ACP）。
>
> 当前决策：**第一期落地 MCP 服务端**。Plume.exe 自带一个 `mcp` 子命令，让 Codex、Claude Code、Antigravity 等 AI 工具在它们自己的对话里读写 Plume 文档，Plume 窗口实时显示 AI 改了什么。**第二期再评估 ACP**，也就是在 Plume 内置 AI 对话面板，详见第 13 节。

---

## 1. 目标与非目标

### 1.1 目标

1. **在 AI 工具里对话，操作 Plume**：用户在 Codex / Claude Code / Antigravity（以及任何支持 MCP 的客户端）中说"把这篇文档第二节改写一下""新建一篇周报"，AI 通过 Plume 提供的工具完成增删改。
2. **在 Plume 里看到进度**：被修改的文档、被修改的块、是哪个 AI 在改、改了几步，都在 Plume 界面里实时可见，并且可以撤销。
3. **不破坏 Plume 的核心承诺**：
   - 文件仍是磁盘上的纯 `.md`，没有数据库。
   - 没被修改的块按原字节写回，Git diff 保持干净。
   - 用户未保存的输入永远不会被 AI 静默覆盖。
4. **Plume 没开着也能用**：这时直接读写磁盘文件，不强制拉起窗口。
5. **配置简单**：三家客户端都只需要一行 stdio 配置，设置页提供一键写入。

### 1.2 非目标（第一期不做）

- Plume 内置 AI 对话界面、模型调用和 API Key 管理（这些属于第 13 节的 ACP）。
- 编辑白板内容。白板块只读，对 AI 显示为占位描述。（后来已支持，见 5.6）
- 远程访问。只服务本机、当前 Windows 用户。
- 执行命令、访问网络、读写工作区之外的文件。

---

## 2. 业内做法调研

| 方案 | 代表产品 | 对话发生在 | 编辑器能看到什么 | 与本需求的契合度 |
| :--- | :--- | :--- | :--- | :--- |
| **0. 直接改磁盘文件** | 任何 AI 编码工具 + 任何编辑器 | AI 工具 | 只能看到"文件变了" | Plume 现在就支持（`fs_watch` 自动重载），但不知道是谁改的、改了哪里，也不能按步撤销 |
| **1. 编辑器提供 MCP 服务端** | Bear 2.8（自带 `bearcli mcp-server`）、Obsidian Local REST API 插件（本机 HTTP + token）、Claude Code 的 VS Code / JetBrains 集成 | AI 工具 | AI 每一次调用编辑器工具的请求和结果 | **高**，就是本需求的形态 |
| **2. 编辑器作为 ACP 宿主** | Zed、JetBrains（Codex、Claude Agent、Gemini CLI 等都通过 ACP 接入） | 编辑器内 | AI 的计划、每一步工具调用的状态、diff，全部可见 | 进度最完整，但对话要搬进 Plume，工作量大，放到第二期 |

**结论**：先做方案 1。它和方案 0 能共存：AI 也可能绕开 Plume 的工具、直接用自己的文件读写功能改文件，这条路径保持现有的磁盘同步行为不变（见 6.6）。

### 2.1 MCP 方案对"进度"的天然限制

MCP 里 Plume 是**被调用方**。Plume 只能看到 AI 调用 Plume 工具的那部分；AI 的推理、计划、对其他工具（shell、浏览器等）的调用，Plume 都看不到。所以第一期的"进度"定义为：

- **一定能看到的**：每一次读、写、新建、删除的请求，被改的文档和块，修改前后的差异，发起操作的客户端。
- **尽力而为的**：AI 主动调用 `report_progress` 上报的计划和阶段（见 5.4）。是否调用取决于模型，**不保证**。

要完整、可靠地显示计划，只能靠 ACP（第 13 节）。

---

## 3. 总体架构

```text
┌────────────────────────┐   stdio (JSON-RPC, MCP)   ┌──────────────────────────┐
│ Codex / Claude Code /  │ ◀───────────────────────▶ │  Plume.exe mcp            │
│ Antigravity / ...      │                           │  （MCP 桥接进程，无窗口）  │
└────────────────────────┘                           └────────────┬─────────────┘
                                                                  │
                                   ┌──────────────────────────────┴───────────────────┐
                                   │ 有正在运行的 Plume？                             │
                     是 ─────────────┤                                                  ├──────── 否
                                   └──────────────────────────────────────────────────┘
                     ▼                                                                        ▼
   命名管道 \\.\pipe\Plume.Agent.<user>.<pid>                                     无界面模式（Headless）
   （仅当前用户、拒绝远程连接、带 token）                                        直接读写磁盘
                     ▼                                                         （同一套 doc_ops 编辑引擎）
   ┌─────────────────────────────────────────┐
   │ Plume GUI 进程                          │
   │  agent::host  ─▶ UI 线程 ─▶ doc_ops      │
   │  ├ 已打开的标签：改内存文档 + 撤销栈     │
   │  ├ 未打开的文件：读盘 → 修改 → 原子写回  │
   │  └ 活动记录 / 顶栏状态 / 块闪烁 / 侧栏    │
   └─────────────────────────────────────────┘
```

### 3.1 为什么用"同一个 exe 的子命令 + stdio"

| 备选 | 优点 | 缺点 | 结论 |
| :--- | :--- | :--- | :--- |
| **`Plume.exe mcp`（stdio）** | 三家客户端都支持 stdio，配置最统一；不占端口，不用在配置里写 token；和 `Plume.exe` 同一份二进制，可直接复用 Markdown 编解码，在 Plume 没开时也能工作；不增加安装包里的文件 | GUI 子系统的 exe 用 stdio 需要验证（见 3.2）；会和热更新相互影响（见 8.3） | **采用** |
| Plume 进程内提供 Streamable HTTP（127.0.0.1:端口 + token） | AI 直接连到 GUI 进程，链路少一跳 | Plume 必须开着；要处理端口冲突；token 得写进第三方配置文件；多窗口时要配多个端口 | 不采用，可作为日后可选项 |
| 单独再发一个 `plume-mcp.exe` 控制台程序 | stdio 行为最标准 | 打破单文件分发，热更新要多替换一个文件 | 只作为 3.2 验证失败时的备选 |

### 3.2 GUI 子系统下的 stdio（M0 必须验证）

`src/main.rs` 声明了 `windows_subsystem = "windows"`。父进程用管道重定向标准输入输出（`STARTF_USESTDHANDLES`）启动 GUI 子系统程序时，句柄照样会被继承，`std::io::stdin()/stdout()` 理论上可用。Node（Claude Code、Antigravity）和 Rust（Codex）的子进程 API 都是这样启动的。**M0 要用三家客户端实测**，失败就退回单独的 `plume-mcp.exe`。

### 3.3 `mcp` 子命令必须最早分流

`main()` 现在依次执行：加载偏好 → 处理集成相关参数 → 单实例转发（`try_forward_to_existing`）→ 启动 GPUI。`mcp` 必须**放在单实例转发之前**分流，并且完全不初始化 GPUI：

- 否则 `collect_initial_paths` 会忽略不存在的路径，按"空路径"把请求转发给已有实例，结果把窗口唤到前台。
- 桥接进程也不应创建窗口、不注册单实例监听、不清理 `.old`（见 8.3）。

```rust
// main() 开头，panic 日志之后
if args.first().map(String::as_str) == Some("mcp") {
    std::process::exit(agent::bridge::run_stdio(&args[1..]));
}
```

---

## 4. 模块划分

```text
src/agent/
├── mod.rs
├── protocol.rs      MCP JSON-RPC 消息类型、协议版本协商（只实现用到的子集）
├── tools.rs         工具定义（名称、描述、JSON Schema）与参数校验，桥接端和 Plume 端共用
├── board_ops.rs     白板读写：`read_board`、`draw_board`、`edit_board`（画图和局部修改本身在 `whiteboard/figure/`）
├── doc_ops.rs       纯函数编辑引擎：引用定位、文本拼接、重新解析、块 ID 复用、差异计算（不依赖 GPUI，可单测）
├── paths.rs         路径沙箱：规范化、限定在工作区内、拒绝 junction/符号链接逃逸、限制扩展名
├── discovery.rs     实例发现文件的读写与清理
├── bridge.rs        `Plume.exe mcp`：stdio ⇄（命名管道 或 无界面模式）
├── headless.rs      无界面模式：直接在磁盘上执行 doc_ops
├── host.rs          Plume 进程内的命名管道服务端，把请求投递到 UI 线程
└── activity.rs      活动记录（内存环形缓冲 + 落盘日志）
src/workspace/ops/agent_ops.rs           窗口侧执行工具调用（改已打开的标签、确认请求、活动记录）
src/workspace/chrome/agent_review_bar.rs 正文内审阅：块标记、底部审阅条（进度、确认请求）
src/workspace/chrome/agent_panel.rs      右侧 AI 面板（进行中、待审阅、时间线）
src/workspace/home_view/settings_view/agent.rs  设置 → AI 工具接入（开关、确认策略、严格模式、客户端一键接入）
```

**MCP SDK 选型**：官方 Rust SDK `rmcp` 依赖 tokio 运行时，而 Plume 目前只用 `futures` 和 GPUI 自带的执行器。第一期用到的 MCP 只有一个很小的子集：`initialize`、`notifications/initialized`、`ping`、`tools/list`、`tools/call`，外加客户端取消请求的通知。**建议用 `serde_json` 自己实现**，避免引入 tokio、撑大安装包。如果以后要用资源订阅、`elicitation` 等更多能力，再评估是否换成 `rmcp`。

协议版本：`initialize` 时按客户端声明的版本协商，代码里维护一份已验证可用的版本列表；客户端版本不在列表里时，回应列表中最新的版本。

---

## 5. 工具设计

工具名不加前缀，客户端会自己加命名空间（例如 Claude Code 显示为 `mcp__plume__read_doc`）。设计原则：

- **先读后改，改了要能验证**：每个读接口都返回块引用；每个写接口都返回修改后的摘要和新的块引用。
- **按块或精确文本定位，绝不整文件覆盖**：没被修改的块保持原字节不变。
- **一次调用 = 一个撤销步骤 = 一条活动记录**。
- 所有路径既可以是绝对路径，也可以是相对于实例工作区根目录的路径。

### 5.1 块引用（block ref）

`RichDoc` 的块 ID 是进程内计数器分配的 `u64`。切换源码模式、后台标签休眠（`hibernate_all_clean_bg_tabs`）、重新从磁盘加载都会**重建 ID**，所以块 ID 不能直接给 AI 用。

块引用的格式是 **`<序号>~<指纹>`**，例如 `b17~9c41e2a0`：

- 序号：块在文档中的位置（从 0 开始）。
- 指纹：`content_fingerprint_ignoring_id()` 截短后的 32 位十六进制。

解析规则：

1. 序号对应的块指纹一致 → 命中。
2. 不一致 → 在全文里找指纹相同的块：恰好一个 → 命中（说明用户在前面插入或删除了块，位置挪了）。
3. 找不到，或者有多个 → 返回 `stale_ref` 错误，并附上该位置当前的块内容，让 AI 重新读取。

这样不需要整篇文档级别的版本号。用户在别处打字不会让 AI 的引用失效，只有目标块本身被改动时才会冲突。这是一种以块为粒度的乐观并发控制。

### 5.2 只读工具

| 工具 | 参数 | 返回 |
| :--- | :--- | :--- |
| `get_context` | — | Plume 版本；运行模式（`live` 或 `headless`）；工作区根目录；已打开的标签（路径、是否未保存、是否当前标签、是否处于源码模式）；当前选区（文本与块引用）；打开着的白板 `open_whiteboard`（路径、`ref: "open"`、对应的块引用） |
| `list_files` | `glob?`、`limit?` | 工作区内的 Markdown 文件列表（路径、大小、修改时间），忽略规则与 `fs_watch` 一致（`.git`、`node_modules`、`target` 等） |
| `search` | `query`、`regex?`、`case_sensitive?`、`glob?`、`limit?` | 按文件分组的命中结果：路径、块引用、行号、上下文片段。**和功能清单里的"全局搜索"共用同一套搜索引擎** |
| `read_doc` | `path`、`view: "markdown" \| "blocks" \| "outline"`、`start_block?`、`max_blocks?` | `markdown` 返回原文；`blocks` 返回 `[{ref, kind, level?, markdown}]`；`outline` 只返回标题树和块引用。大文档默认先返回 outline 并提示分页 |

| `read_board` | `path`、`ref?`、`column_mm?`、`image?`（默认 `true`） | 白板的图片，以及方框、连线、评论、问题清单和印刷字号，见 5.6。有白板打开着时默认读画布上的那块；有多块白板又没给 `ref` 时只列清单 |

文档来源：如果文档在某个标签里打开着，读的是**内存中的当前内容，包括未保存的修改**，并在结果里标出 `unsaved: true`；否则读磁盘。

### 5.3 写入工具

| 工具 | 参数 | 行为 |
| :--- | :--- | :--- |
| `create_doc` | `path`、`markdown`、`open?`（默认 `true`） | 文件已存在就报错；父目录不存在就创建；在 live 模式且 `open` 为 true 时，在后台标签里打开，不抢焦点 |
| `edit_doc` | `path`、`edits: [{op, ref, markdown?}]` | `op` 可以是 `replace`、`insert_before`、`insert_after`、`delete`。一批修改原子执行：任何一个引用失效，整批都不生效 |
| `replace_text` | `path`、`old_text`、`new_text`、`expected_count?`（默认 1） | 语义和常见的 `str_replace` 一样：`old_text` 在全文 Markdown 中必须恰好出现 `expected_count` 次。模型对这种用法训练得最充分，适合小改动 |
| `append_doc` | `path`、`markdown`、`after_heading?` | 追加到文末，或追加到指定标题下那一节的末尾 |
| `draw_board` | `path`、`mermaid` 或 `figure`、`ref?`、`position?`（`after` 默认、`before`、`replace`、`add`）、`after_heading?`、`palette?`、`look?`、`column_mm?`、`image?` | 把 Mermaid 或科研图描述画成可编辑的白板：插入、整张重画，或加到已有白板的空地上，见 5.6 |
| `edit_board` | `path`、`changes`、`ref?`、`palette?`、`look?`、`column_mm?`、`image?` | 按元素 id 局部修改白板，用户手画的也能改，见 5.6 |
| `rename_doc` | `path`、`new_path` | 同时更新已打开的标签；**不改其他文档里指向它的链接**（双链功能落地后再做） |
| `delete_doc` | `path` | 移入回收站（`IFileOperation` + `FOF_ALLOWUNDO`），并按确认策略处理（见 7.4）；已打开的标签按"被外部删除"处理，保留内存里的正文 |
| `open_doc` | `path`、`ref?` | live 模式下打开文档并滚动到指定块，复用现有的源码定位闪烁效果；不抢焦点，窗口在后台时只让任务栏按钮闪烁（用户可能正在 AI 客户端里打字）；headless 模式下启动 Plume 打开该文件 |

### 5.4 进度上报（尽力而为）

| 工具 | 参数 | 行为 |
| :--- | :--- | :--- |
| `report_progress` | `message`、`step?`、`total?`、`done?` | 只更新 Plume 的审阅条和右侧面板的"进行中"，不碰文档 |

在 `initialize` 返回的 `instructions` 里引导 AI：

- 操作多个文件或多个步骤之前，先调用 `report_progress` 上报计划，每完成一步再调一次。
- 改 Markdown 时优先用 Plume 的工具，而不是自己的文件读写工具，这样用户能在 Plume 里撤销。
- 写入前先 `read_doc` 获取块引用。

模型可能不遵守，界面上不能依赖这些上报（见 2.1）。

### 5.5 错误约定

工具层面的错误返回 `isError: true`，正文里给出机器能读的 `code` 和面向模型的修复建议：

| code | 含义与建议 |
| :--- | :--- |
| `stale_ref` | 块已经变了，附上当前内容，建议重新 `read_doc` |
| `not_found` / `ambiguous` | `replace_text` 匹配了 0 次或多次，附上匹配次数 |
| `outside_workspace` | 路径越界 |
| `busy` | 用户正在白板上拖动、打字或开着对话框；白板打开着时要改正文；用户正在该块里输入法组字。建议稍后重试 |
| `denied` | 用户在 Plume 里拒绝了这次操作，或 AI 接入已关闭 |
| `unsaved_conflict` | 只在用户选择"严格模式"时出现，见 6.4 |
| `edited_by_user` | 要重画的白板被用户动过，不覆盖；建议用 `edit_board` 局部修改，或画在旁边 |

### 5.6 白板与科研图

AI 写 Mermaid（模型架构图、实验流程图）或科研图描述（通路图、机制图、多面板图），Plume 负责排版、配色和样式，画出来的是普通白板，用户可以接着改。数据图不在范围内。

- **为什么不让 AI 直接写场景 JSON**：一张图几十 KB，坐标要靠猜，文字常常溢出或重叠。Mermaid 短得多，布局由 Plume 计算。
- **科研图描述**：位置有含义的图（在细胞核里、在膜上）Mermaid 排不出来，改用 `figure`。节点写在 `[列, 行]` 网格上，可以是小数；列宽行高按内容算。`regions` 画在节点后面，有 `area`、`cell`、`nucleus`、`organelle`、`membrane`（磷脂双层）；`edges` 的 `kind` 有 `activate`、`inhibit`（⊣）、`line`、`both`；`panels` 是多面板，自动编号 a、b、c。写错时指出是哪个节点、区域或连线。代码在 `figure/spec.rs`。
- **公式**：节点写 `tex`，或者 Mermaid 里整个标签写成 `$…$`，排成矢量公式；很简单的直接转成 Unicode 文字。用户双击公式可以再编辑。
- **印刷尺寸**：`width_mm` 给图加一个毫米画框，导出的 PDF、SVG、PNG 按这个宽度出图，画框上显示印出来的字号。
- **角色配色**：节点写 `:::input`、`:::process`、`:::emphasis`、`:::output`，颜色由 `palette` 决定：`soft`（默认）、`colorblind`（色盲友好）、`gray`（灰度印刷）。源码里自己定义了同名 `classDef` 时以源码为准。
- **样式**：`look` 为 `paper`（默认：线条工整、常规字体、实心三角箭头）或 `hand`（手绘）。用户在白板顶栏也能一键互换，一步撤销；重画时不写 `look` 就沿用图现在的样式。
- **来历**：源码、配色、样式和画面指纹记在场景的 `appState.plumeFigure` 里。`read_board` 把源码还给 AI，结构要大改时用 `position: "replace"` 整张重画，小改用 `edit_board`；用户写的评论会带到新图上。
- **局部修改**：`edit_board` 的 `changes` 按顺序执行，有 `set`、`add`、`connect`、`move`、`delete`，一条做不了就整批不生效，并说明是第几条、哪个元素。新节点用 `next_to` 和 `side` 说明放在谁旁边，由 Plume 找空地，不让 AI 猜坐标；字变长时先加宽，挤到旁边就折行；画框装不下时撑大。锁定的元素和评论不能改。返回新增、删除的 id。代码在 `figure/edit.rs`。
- **加到已有白板**：`position: "add"` 把新图放进那块白板的空地。元素 id 没重名就保留，重名的换新，并在 `renamed` 里返回对应关系。
- **画布打开时**：白板工具读写的是画布，不是文档里的旧内容（`mode: "canvas"`，`ref` 是 `"open"`）。一次调用一步撤销，底部提示是谁改的；用户正在拖动、打字时返回 `busy`。关闭白板时和用户自己画的一起写回文档，所以这部分不进正文审阅；这期间 AI 不能改这篇文档的正文。代码在 `whiteboard/session/agent.rs`。
- **谁改的**：AI 用 `edit_board` 改的不算用户改过，来历里记 `adjusted: true`，之后仍可整张重画；用户在画布上撤销、重做时，来历跟着画面走。
- **不覆盖用户的手工修改**：指纹对不上（移动、改字、增删过元素，或只换了其中几个元素的样式）就返回 `edited_by_user`；不是 `draw_board` 画的白板也不能替换。这两种白板都可以用 `edit_board` 改，文档里的改动照常经过审阅。只加评论、整张切换论文和手绘样式不算改过：存盘时照着切换一遍，结果完全一样就更新来历里的样式和指纹。
- **自动检查**：返回值的 `checks` 列出重叠、文字装不下、连线穿过形状、跨画框的连线等问题；`print` 按 `column_mm`（默认单栏 89 mm，双栏 183 mm）估算印刷尺寸和最小字号，小于 5 pt 时提示改方向或改用双栏。
- **图片**：结果里带一张 PNG（长边不超过 1568 像素、不超过 2 MB）。带图的结果不附 `structuredContent`，因为有的客户端见到结构化内容就会丢掉图片；同样的内容都在文本里。
- **线程**：live 模式下排版和出图放在后台线程，写入文档前在 UI 线程重新核对块引用，画图期间用户照常打字。
- **确认级别**：和修改文档相同，只有"每次都确认"才问。

---

## 6. 编辑语义（doc_ops）

### 6.1 统一走"文本拼接 → 重新解析 → 复用块 ID"

所有写操作都换算成对当前 Markdown 全文的文本拼接，只保留一条实现路径：

1. 用 `emit_with_spans()` 拿到当前全文和每个块的字节区间（`block_source_line_range` 用的就是它）。
2. 把块引用或 `old_text` 换算成字节区间，在文本上做插入、替换、删除。块级操作在拼接时补齐空行，保证块和块之间分隔正确。
3. 用 `RichDoc::from_markdown` 重新解析拼接后的全文。
4. **复用块 ID**：按 `content_fingerprint_ignoring_id` 对新旧块序列做最长公共子序列匹配，没变的块继承旧 ID。这样排版缓存、Mermaid、公式、图片的预览都不会失效，界面不会闪；变化的块分配新 ID，同时得到"哪些块变了"的列表，供界面高亮使用。
5. 先 `push_undo()`，再用 `adopt_content()` 换上新内容并标记为未保存。整次工具调用只记一个撤销步骤。

为什么不直接用 `block_ops` 做结构化的插入和替换：块可能嵌在引用或列表这样的容器里（`nest`），结构化拼接要处理容器路径、有序列表重新编号、脚注定义等一大堆边界情况；而文本拼接复用的是 Plume 现成的、经过往返测试的解析器，正确性更有保障。成本是每次写入都要重解析整篇文档：1 MB 文档约 155 ms，在可接受范围内；超过 256 KB 的文档放到后台线程解析（和源码模式的做法一致），只把最后换上内容这一步放在 UI 线程。

**按原字节写回**：拼接只改动目标区间，其他文本原样保留；重新解析后，没变的块对应的原文也没变，所以保存时这些块的字节和原来一致。**需要单测覆盖**：任意编辑之后，未修改区域按字节比较必须完全相同。

### 6.2 光标与用户并发输入

- 所有修改都在 UI 线程的一帧之内完成，不会和用户的按键交错执行。
- 如果用户光标所在的块没被修改，光标按块 ID 复用自动跟着走（第 4 步保证 ID 不变）。如果光标所在的块被替换了，光标落到替换后块的开头，并在顶栏提示一次。
- 用户正在用输入法组字（`ime_marked_range` 非空）的块，修改返回 `busy`，等组字结束再重试。

### 6.3 源码模式

如果目标标签处于源码模式，文档内容以源码编辑器里的文本为准：

- 对源码文本做同样的拼接，交给源码编辑器自己的撤销栈记录；
- 写入后按源码模式现有的后台增量解析流程刷新；
- 块引用基于这段源码解析出来的块计算。

**接口已确认（gpui-kit 1.0）**：源码编辑器是 `EditorState`，引擎在 `gpui-base 1.0` 的 `InputBaseState` 里。它的程序化编辑接口会记入撤销：

- `insert` 和 `replace` 都以 `EditIntent::Atomic` 记为一步撤销，作用于当前选区；
- `replace_all` 整体替换全文，也可以撤销；
- 用户的选区可以用 `selections()` 和 `set_selections()` 保存、恢复。

所以做法是：先保存用户的选区 → 用 `set_selections` 选中目标字节区间 → 调用 `replace` → 把用户选区按偏移量平移后恢复。

注意不能用 `set_value`，它会清空撤销历史。

### 6.4 保存策略

AI 很可能接下来会用自己的文件读取工具，或者跑 `git diff` 来检查结果。如果改动只停留在 Plume 内存里，AI 看到的就是旧内容。因此：

| 修改前标签的状态 | 默认行为 |
| :--- | :--- |
| 文件没打开 | 读盘 → 修改 → `fileio::write_atomic` 写回，保留原有 BOM 和换行符（`FileFormat`） |
| 已打开，没有未保存修改 | 改内存文档，并**立即保存**。撤销栈仍然保留，用户在 Plume 里撤销会让文档变成未保存状态 |
| 已打开，**有未保存修改** | 只改内存文档，**不保存**；返回 `saved: false` 并说明原因，告诉 AI 磁盘上还是旧内容 |

设置里提供"严格模式"：文档有未保存修改时直接拒绝写入（返回 `unsaved_conflict`），留给比较谨慎的用户。

写盘后要同步更新标签的 `disk_stamp`，否则 `disk_sync` 会把自己的写入误判成外部修改，再走一遍重载。

### 6.5 休眠标签与延迟加载标签

- 延迟加载标签（`pending_path` 非空）按"未打开"处理，直接改磁盘，下次切到这个标签时自然会读到新内容。
- 休眠标签同理。为了不让休眠和 AI 写入互相干扰，参照现有的 `whiteboard_upload_tabs`：工具调用执行期间，目标标签不参与休眠。

### 6.6 AI 绕过 Plume 直接改文件

这种情况保持现在的行为（`tabs/disk_sync.rs`）：干净的标签静默重载，有未保存修改的标签提示冲突。另外做一个小增强：活动侧栏记录一条"外部修改"，并对重载前后做块级差异比较、高亮变化的块（复用 6.1 第 4 步的匹配算法）。这样即使 AI 没用 Plume 的工具，用户也能看到改了哪里。

---

## 7. Plume 侧的界面与控制

> 实现说明（第一批落地后修订）：最初设计的顶栏状态胶囊和侧栏"AI 活动"页已经取消——用户认为它们是硬塞进现有界面的。现在的做法参照 Cursor、Zed、JetBrains：改动在正文里就地审阅（7.2），活动放在独立的右侧面板（7.3）。界面遵循 `docs/DESIGN.md` 和 `docs/design/MOTION_REFACTOR_DESIGN.md`。

### 7.1 操作中的状态

- 不再有顶栏胶囊。AI 正在操作时（最后一次调用后 8 秒内，或报了进度、还没报完成，最长 2 分钟），编辑区底部的审阅条最前面多一个转圈图标，"Claude Code 正在修改 周报.md · 第 2/5 步 · 整理本周进展"放在它的提示里，点它打开右侧面板；完整的进度在右侧面板的"进行中"。
- 不分"操作中 / 审阅中"两个阶段：和 VS Code、Zed 一样，AI 还在写时就可以保留或撤销已有的改动，审阅条只多一个转圈图标。
- 客户端名称取自 `initialize` 里的 `clientInfo.name`，比如 `claude-code`、`codex` 之类，并映射成友好名称；不认识的名称原样显示。
- 专注模式和演示模式下不显示，只在活动记录里留痕。

### 7.2 正文内审阅

- 改的是已打开（已加载）的标签时，按 VS Code 的红删绿增显示前后对比，**一直保留到用户点"保留"或"撤销"**：新加或改过的块整行淡绿底，改写过的块上方是旧版本、整行淡红底，两边真正变了的字再深一档；整块删掉的内容在原位置整行淡红底显示。左缘各有一道同色细条，相邻的改动底色连成一片。旧内容按原来的块样式（标题、列表、加粗…）显示，不加删除线；代码、图表这类块显示原文（带语法高亮），最多 12 行；白板直接画出改前那张图，字数按画面里的文字算；表格逐格标出变了的字。大半行都变了时只铺行底色，不再逐字加深。旧内容只是显示，不能编辑、不会保存。红绿是 `docs/DESIGN.md` 单一强调色的唯一例外（主题里的 `diff_added` / `diff_removed`）。刚改完或跳到某处时，那处的底色加深约 1.2 秒（复用“定位到源码”的节奏，遵循 `reduce_motion`）。
- 改动已经按 6.4 的保存策略生效："保留"只清除标记；"撤销"复用一次修改一步的撤销，从最近的一次往回撤，某次之后用户又改过就停下并提示。AI 的修改当时自动存了盘的，撤销后也存盘，磁盘回到改之前。
- 编辑区底部居中浮出审阅条，参照 VS Code 的编辑区浮条和 Zed 的 agent diff 工具栏，只放图标，文字都在提示里：`[转圈] ↑ 2/3 ↓ [对比开关] [✓ 保留] [↩ 撤销] [下一个文件]`。相邻的被改块算一处，↑ ↓ 逐处滚动并闪一下；"下一个文件"只是图标（提示里写文字），只在别的标签也有待审阅改动时出现。谁改的、改了几处放在右侧面板。编辑区窄于 360px 时先去掉"2/3"计数。审阅条用 `motion::overlay_presence` 进退场，退场时按最后一帧的内容淡出。
- 审阅条只在编辑区显示，切到主页、设置页或打开白板时立刻撤下（不播退场）。
- 有待审阅改动的标签，标签上显示一个强调色小圆点。
- 不标记的情况：源码模式（改动交给源码编辑器自己的撤销栈）、没打开或休眠的文件（直接改磁盘）。纯删除的块没有可标的位置，只在时间线里记录。
- **默认不抢焦点、不自动切换标签**。

### 7.3 右侧 AI 面板

编辑区右侧一个可收起的面板，样式和左侧栏对称（同样的浮卡、35px 标题栏、`SPRING_PANEL` 开合），默认收起，开合状态记在设置里。顶栏右侧的图标开合它，只在允许 AI 工具连接时出现。右侧同一时间只放一个面板：打开它会收起快捷键抽屉，反之亦然。窗口太窄、左右两个侧栏放不下时（编辑区不足 520px），打开一边就收起另一边，窗口变窄时先收右边。

面板内容从上到下分段：

```text
进行中   ● Claude Code 正在修改 周报.md
         第 2/5 步 · 整理本周进展  ▬▬▬▬▬▭▭▭
待审阅   ● 周报.md   Claude Code 改了 3 处      [保留] [撤销]
时间线   ● Claude Code · 刚刚 · 进行中
           14:35  修改  周报.md   改了 2 块        [定位] [撤销]
           14:34  新建  草稿/大纲.md               [定位]
           14:33  进度  整理本周进展
```

- 还没有任何活动时，面板列出三步用法（接入并重启 AI 工具、用 Plume 打开文件夹、到 AI 工具的对话里说话），附「AI 工具设置」和「复制示例」按钮。这是给外部 AI 工具用的「活动」页；在 Plume 里直接对话见第 13 节。
- 时间线按会话（一个 MCP 连接算一个会话）分组，新的在上；读取操作默认隐藏，标题栏的"显示读取"切换。
- 时间线里的 **[撤销]**：只有这一步之后该文档没有别的修改时才能直接撤销，否则按钮置灰并提示在编辑器里撤销。
- **撤销整个会话**（P2）：对会话涉及的每篇文档，恢复到会话开始前的快照；如果期间用户也改过这篇文档，就跳过并列出来。
- 活动记录落盘到 `%APPDATA%/Plume/agent/activity.log`（按大小轮转）。headless 模式下的操作也写到这里，Plume 下次启动时在时间线顶部显示"Plume 关着时 AI 改了 N 个文件"。
- 面板分「对话」（第 13 节）和「活动」两页；面板本身只管外框、标签和开合，每段各自渲染。等待确认的操作在两页都显示。

### 7.4 确认策略

设置 → AI 工具接入 → "需确认的操作"：

| 级别 | 新建 | 修改 | 重命名 | 删除 |
| :--- | :---: | :---: | :---: | :---: |
| 宽松 | — | — | — | — |
| **默认** | — | — | — | ✔ |
| 谨慎 | — | — | ✔ | ✔ |
| 每次都确认 | ✔ | ✔ | ✔ | ✔ |

确认请求出现在编辑区底部的审阅条上（用强调色描边区分，不借用警告通知；这是审阅条上唯一带文字说明的情况）：点击"允许"或"拒绝"，60 秒内没有响应就视为拒绝。右侧面板顶部的"待确认"也有同一个请求。在主页或设置页上收到请求时自动打开右侧面板；面板收着时顶栏的 AI 图标带一个小圆点。窗口在后台时另发一条系统通知提醒。工具调用在此期间一直等待。注意客户端有工具调用超时，Antigravity 默认是每次调用 3 分钟，确认等待时间必须远小于这个值。删除操作无论如何都只是移入回收站。

MCP 的 `elicitation` 机制可以让客户端在 AI 对话里向用户确认，但各家客户端支持程度不一，第一期不依赖它。

### 7.5 "先审阅再应用"（P2）

开启后，`edit_doc` 和 `replace_text` 不直接生效，而是在文档里显示一个待确认的差异视图：新增的块绿底，删除的块红底划线，用户点"接受"或"拒绝"。工具调用一直等到用户做出决定（同样受 7.4 的超时限制），然后返回结果。

---

## 8. 进程、发现与生命周期

### 8.1 实例发现

每个 Plume GUI 进程启动时：

1. 生成 32 字节随机 token。
2. 创建命名管道 `\\.\pipe\Plume.Agent.<user>.<pid>`（安全设置见 9.1）。
3. 写入 `%APPDATA%/Plume/agent/instances/<pid>.json`：

```json
{
  "pid": 12345,
  "pipe": "\\\\.\\pipe\\Plume.Agent.alice.12345",
  "token": "<base64>",
  "version": "0.6.0",
  "protocol": 1,
  "workspace_root": "D:\\notes",
  "open_files": ["D:\\notes\\周报.md"],
  "focused_at": 1765862400
}
```

`workspace_root`、`open_files` 和 `focused_at` 在切换工作区、开关标签、窗口获得焦点时更新，用 `write_atomic` 写入。进程正常退出时删除这个文件；桥接进程读取时检查 pid 是否还活着，顺手清理残留文件。

`--new-window` 会产生多个 GUI 进程，每个进程各自登记。

### 8.2 路由规则

桥接进程对每次工具调用按目标路径选择实例：

1. 已经打开这个文件的实例；
2. `workspace_root` 包含这个路径的实例，有多个时选包含层级最深的；
3. 最近获得过焦点的实例；
4. 一个实例都没有 → headless 模式。

不带路径的工具（`get_context`、`list_files`、`search`）用第 3 条选出的实例。Plume 在会话中途启动或退出时，桥接进程会在下一次调用时重新发现实例，切换过程对 AI 透明，但 `get_context.mode` 会随之变化。

### 8.3 与热更新的冲突（必须先改 updater）

AI 客户端会让 MCP 服务端进程常驻整个会话，可能长达数小时。现有的热更新流程（`platform/updater.rs` 里的 `SwapGuard::swap`）是这样的：

1. 先删除 `Plume.exe.old`；
2. 再把正在运行的 `Plume.exe` 重命名为 `Plume.exe.old`。

问题在于：如果上一次更新留下的 `Plume.exe.old` **还在被某个桥接进程运行**，第 1 步会删除失败（而且错误被忽略），第 2 步就会因为目标文件已存在而失败，导致**本次热更新失败**。启动时的 `cleanup_stale_old_binary` 也同样删不掉它。

修改方案：

- 备份文件名改为唯一的 `Plume.exe.old.<时间戳或 pid>`；
- `cleanup_stale_old_binary` 改为按通配符清理所有 `Plume.exe.old*`，删不掉的（仍在运行）留到下次再清；
- 桥接进程连接 GUI 实例时交换 `protocol` 版本号。热更新后 GUI 进程会换成新版本，管道断开，桥接进程重新发现实例后发现协议版本不兼容，就返回明确错误，提示用户在 AI 客户端里重启 Plume MCP（例如 Claude Code 的 `/mcp`）。协议版本兼容时继续正常工作。

热更新期间如果有工具调用正在执行，返回可重试错误；交接完成后，新进程按 8.1 重新登记。

`SwapGuard::swap` 这段逻辑在 gpui-kit 1.0 升级中没有改动，上面的问题依然存在。升级方案（[GPUI_KIT_1.0_UPGRADE_PLAN.md](../archive/GPUI_KIT_1.0_UPGRADE_PLAN.md) 5.2 节）把"从 v0.5.2 热更新到新版本"列为待人工验证项，`.old` 命名的修改可以和那次实测合并成一轮验证。

### 8.4 桥接进程 ⇄ GUI 的协议

在命名管道上传输按行分隔的 JSON，双向通信：

1. 桥接进程连接后先发 `hello {token, protocol, client_info}`。
2. GUI 校验 token，回复 `welcome {version, protocol}`，之后转发 MCP 的 `tools/call`。
3. GUI 的 `host` 线程收到请求后，用 `cx.spawn` 加 `entity.update` 投递到 UI 线程执行，模式和现有单实例监听器处理外部打开请求一样（`workspace/mod.rs` 里的 `external_open_rx`）。
   - **启动时机**：从 gpui-kit 1.0 起，`open_window` 返回的是 `Task`，窗口和工作区实体要等任务完成后才可用。现在单实例监听已经挪进 `workspace::open` 里那个 `cx.spawn` 异步任务，排在 Root 样式设置和热交接还原之后。
   - agent host 也必须放在同一个任务里、同一位置之后启动。命名管道和发现文件（8.1）要等窗口就绪、热交接还原完成后才创建，否则 AI 的请求可能在工作区实体还不存在时就到达。
4. 单条消息上限 8 MB；超过 1 MB 的 `read_doc` 结果强制分页。
5. 客户端发出取消请求时，对还没开始执行的调用直接丢弃；已经开始执行的调用不中途打断，保证原子性。

---

## 9. 安全

### 9.1 本机通道

- 命名管道使用显式的安全描述符：**只给当前用户 SID 授权**。不沿用 `single_instance.rs` 那种默认 DACL 的做法（传 `None`）。同时加上 `PIPE_REJECT_REMOTE_CLIENTS` 拒绝远程连接。
- 发现文件放在 `%APPDATA%` 下，默认只有当前用户能访问；token 每次进程启动随机生成，只在内存和这个发现文件里出现。

### 9.2 访问范围

- 只允许访问实例的工作区根目录和当前打开的文件；headless 模式只允许访问用户已登记的工作区（`WorkspacePrefs.workspaces`）。
- 路径先规范化再比较；拒绝 `..`、拒绝通过 junction 或符号链接逃出工作区；拒绝写入 `.git` 等隐藏目录。
- 写入工具只允许 `.md` / `.markdown` 扩展名；`list_files` 和 `search` 只扫描 Markdown 文件。
- 不提供执行命令、访问网络、读取设置或凭据（包括 PicGo 配置）的能力。

### 9.3 开关与审计

- 设置 → AI 工具接入 → **"允许 AI 工具连接"默认关闭**。关闭时，桥接进程的每个工具都返回 `denied`，并说明如何开启。在设置页点"一键接入"时自动打开这个开关。
- 所有写操作都会记入活动日志（7.3）。
- 文档内容对 AI 来说是不可信输入（可能包含提示词注入）。Plume 能做的就是不提供高危工具，以及守住 7.4 的确认策略；剩下的风险由客户端自己的权限模型兜底（三家客户端默认都会询问用户是否允许调用 MCP 工具）。

---

## 10. 客户端配置与一键接入

设置 → AI 工具接入页面：检测各客户端是否已安装，提供"一键写入配置"按钮，以及可复制的配置片段。写入前先备份目标文件，只合并 `plume` 这一项，不覆盖用户原有的其他配置。

| 客户端 | 配置方式 |
| :--- | :--- |
| Claude Code | 执行 `claude mcp add --scope user plume -- "<Plume.exe 路径>" mcp`；没检测到 `claude` 命令时，只显示配置片段 |
| Codex | `~/.codex/config.toml`：`[mcp_servers.plume]`，`command = '<Plume.exe 路径>'`，`args = ["mcp"]` |
| Antigravity | `~/.gemini/config/mcp_config.json`：`mcpServers.plume = { "command": "<Plume.exe 路径>", "args": ["mcp"] }` |
| Claude Desktop | `%APPDATA%/Claude/claude_desktop_config.json`，格式同上 |
| 其他客户端 | 显示通用的 stdio 配置片段 |

`<Plume.exe 路径>` 是安装目录下的 exe 路径。热更新只替换文件、不改路径，所以配置写一次之后长期有效。上表各客户端的配置位置**以接入时的官方文档为准**，实现时再核对一遍。

---

## 11. 测试

1. **doc_ops 单元测试**（纯函数，没有 GPUI）：
   - 块引用解析：命中、位置漂移、冲突、多个匹配；
   - 各类操作在容器嵌套（引用、列表、列表内代码块）、表格、脚注、frontmatter 附近的表现；
   - **未修改区域按字节完全一致**（包括 BOM、CRLF）；
   - 块 ID 复用率：只改一块时，其余块的 ID 全部保留。
2. **协议测试**：在 `cargo test` 里启动 `Plume.exe mcp`（headless），用脚本跑一遍完整的 JSON-RPC 会话：`initialize` → `tools/list` → 读 → 写 → 错误路径。
   白板另测：画图 → 读回 → 重画，用户改过的拒绝覆盖但可以局部修改，加图到已有白板，评论带到新图，其余内容逐字节不变。
3. **桥接测试**：模拟 GUI 端的管道服务，覆盖 token 错误、协议版本不兼容、断线重连、超大消息。
4. **手工矩阵**：Claude Code、Codex、Antigravity 各跑一遍"新建 → 读取 → 改写一节 → 撤销"；另外测：Plume 中途启动或退出、热更新期间调用、标签有未保存修改、源码模式、休眠标签、`--new-window` 多实例。可以用 MCP Inspector 辅助调试。
5. **性能**：1 MB 和 5 MB 文档的 `edit_doc` 端到端耗时、UI 线程阻塞时长，纳入 `scripts/benchmark.ps1`。

---

## 12. 里程碑

| 阶段 | 内容 | 完成标准 |
| :--- | :--- | :--- |
| **M0 验证（1–2 天）** | `mcp` 子命令最早分流；GUI 子系统下的 stdio；`initialize` 和 `tools/list`；headless 模式的 `read_doc` | 三家客户端都能连上并读到文档。stdio 不可用时改走 `plume-mcp.exe` 方案 |
| **M1 Headless** | `doc_ops` 全部写入工具、路径沙箱、活动日志落盘、updater 的 `.old` 命名修改（8.3） | 第 11 节第 1、2 项测试通过；带着 AI 会话热更新不失败 |
| **M2 Live** | 命名管道、实例发现与路由、写入已打开标签、撤销步骤、保存策略、块闪烁（当时做的顶栏状态胶囊已在 M3 返工时取消） | 有未保存修改的标签不会丢字；按块复用 ID 后界面不闪 |
| **M3 体验** | 正文内审阅和审阅条、右侧 AI 面板、确认策略、设置页一键接入、`report_progress`、外部修改差异高亮（6.6） | 手工矩阵全部通过；中英文文案齐全（`locales/*.json`） |
| **M4 P2** | 先审阅再应用、撤销整个会话、`search` 与全局搜索功能合并 | 视反馈决定 |

---

## 13. 第二期：ACP（AI 对话放进 Plume）

Plume 作为 ACP 客户端，在右侧 AI 面板的「对话」页里和 AI 聊天。**第一个支持的是 Claude Code**，其他 AI 工具以后按同样的方式加。

**范围**：只接用户自己装好、登录好的 AI 工具，用它自己的账号。不做 API Key 管理和模型调用；没有装受支持的工具就不能用对话，仍可以走第一期的 MCP。

### 13.1 组成

```
Plume 窗口 ──ACP（stdio）── claude-agent-acp ──── 用户装的 Claude Code
    ▲                                                    │
    └────────── 命名管道 ── Plume.exe mcp ◄──── MCP ─────┘
```

- **适配器**：官方的 `claude-agent-acp`，独立程序，不需要 Node。第一次用时由用户点「下载」，版本写死，校验 SHA-256，放在 `%LOCALAPPDATA%\Plume\agents\`。发布包里还带了一份 Claude Code，用不上，所以只下载开头约 84 MB（`agent/acp/adapter.rs`）。
- **Claude Code**：通过 `CLAUDE_CODE_EXECUTABLE` 指向用户已装的那一份（检测方法和一键接入相同）。没登录时提示在终端运行 `claude`。
- **会话**（`agent/acp/session.rs`）：发第一条消息时才启动；清空对话、关掉总开关或退出 Plume 时结束。断线后再发消息会开新会话，并标明 AI 不记得上面的内容。
- **工作目录**：当前工作区；没打开工作区就用当前文档所在文件夹，再没有就用最近的工作区。当前文档默认随消息附上（只给链接），可以点掉。

### 13.2 改文档仍走第一期的那条路

- 会话里只开放 Claude Code 的联网查询和任务清单工具。命令行和它自己的读写文件工具都不开放：读写文档只能用 Plume 的 MCP 工具，所以访问范围、确认级别、红绿审阅和撤销全部沿用第一期。用白名单，以后 Claude Code 新增工具也不会绕过审阅。
- 只读取用户自己的 Claude Code 设置，不读工作区文件夹里的 `.claude/` 和 `.mcp.json`：那里面可以写钩子命令，打开别人给的文件夹就会执行（已实测）。用户另外配置的 MCP 服务也不带进会话。
- 权限模式固定为“每次都问”，不沿用用户自己 Claude Code 里的自动放行。联网等请求在输入框上方显示允许 / 拒绝。
- 回复里的图片一律不加载，链接只打开网页和 Markdown 文档：回复可能受网页或文档内容影响，不能借图片地址把内容带出去，也不能借链接启动本地程序。

### 13.3 还没做

- 其他 AI 工具（Codex、Gemini CLI 等）；
- 保存和恢复历史对话、选择模型、在消息里引用其他文档或选中的文字。

---

## 14. 待决问题

1. `report_progress` 要不要做？如果模型普遍不调用，界面上会长期空着（5.4）。
2. 有未保存修改时，默认"只改内存不保存"还是默认"严格模式拒绝"（6.4）？
3. headless 模式要不要允许访问没有登记为工作区的目录？比如让 AI 传一个新的工作区路径，要求用户在 Plume 里确认一次（9.2）。
4. 第一期要不要支持图片：例如 `insert_image`，复用媒体库的去重和按日期归档（`~/Pictures/Plume/`）？
5. 发布前要向 Anthropic 确认第二期的用法。[官方条款](https://code.claude.com/docs/en/legal-and-compliance)不允许第三方产品提供 Claude.ai 登录，或代用户走 Free / Pro / Max 等订阅的凭据；同时写明不限制用户用自己的订阅登录未经修改的 Claude Code。Plume 是启动用户自己装好、登录好的 Claude Code，不经手任何凭据，但条款没有直接说到这种情况。[Agent SDK 的品牌规范](https://code.claude.com/docs/en/agent-sdk/overview)还要求产品里用“Claude Agent”之类的叫法，不用“Claude Code”。

已解决：源码编辑器的程序化编辑接口，gpui-kit 1.0 已经提供，见 6.3。

---

## 参考

- [Bear 2.8: BearCLI, Claude Connector, and MCP server](https://blog.bear.app/2026/04/bear-2-8-bearcli-claude-connector-and-mcp-server/) · [Bear CLI FAQ](https://bear.app/faq/command-line-interface/)
- [Obsidian Local REST API（含 MCP）](https://community.obsidian.md/plugins/obsidian-local-rest-api)
- [Zed: Agent Client Protocol](https://zed.dev/acp) · [JetBrains × Zed ACP](https://blog.jetbrains.com/ai/2025/10/jetbrains-zed-open-interoperability-for-ai-coding-agents-in-your-ide/) · [ACP Agent Registry](https://blog.jetbrains.com/ai/2026/01/acp-agent-registry/)
- [Antigravity MCP 文档](https://www.antigravity.google/docs/mcp/)
- [Model Context Protocol 规范](https://modelcontextprotocol.io/specification)
