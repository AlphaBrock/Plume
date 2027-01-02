# Plume 功能路线图

> 基线：Plume v0.5.2（2026-12-16）；2026-12-17 已对照 gpui-kit 1.0 升级（官方 GPUI 0.3.0 后端）核对过一遍
>
> 来源：对 GitHub 上的开源 Markdown 编辑器和业内闭源同类产品的功能调研，参照对象包括 Typora、Obsidian、MarkText、Zettlr、iA Writer、Bear、Ulysses、Yank Note、Ferrite。
>
> 本文只回答两件事：**做什么**、**先后顺序**。每一项真正开工前，按需另写设计文档，例如 [AGENT_MCP_DESIGN.md](design/AGENT_MCP_DESIGN.md)。

---

## 1. 选题原则

候选功能都要过下面四道筛子，不符合的放进第 5 节"不做或暂缓"：

1. **纯文件**：数据仍然是磁盘上的 `.md`。不引入数据库、账号或云端；没被修改的块原字节写回。
2. **快和轻**：不引入浏览器内核；新功能不能拖慢冷启动、增加空闲时的 CPU 占用，或让常驻内存明显上涨。重活放到后台线程，并且按需加载。
3. **离线**：核心功能不依赖网络。
4. **Windows 原生**：能用系统自带能力的就不自己打包，例如拼写检查用系统的 `ISpellChecker`。

### 状态图例

| 状态 | 含义 |
| :--- | :--- |
| 💡 待定 | 列入路线图，还没开始 |
| 📝 设计中 | 已经有设计文档或正在写 |
| 🚧 开发中 | 已经开工 |
| ✅ 已发布 | 已发布，在括号里注明版本号 |

---

## 2. 总览

| 编号 | 功能 | 批次 | 状态 | 主要参考 |
| :--- | :--- | :---: | :---: | :--- |
| R1 | 跨工作区全文搜索与替换 | 第一批 | 🚧 | Typora、Obsidian、VS Code |
| R2 | 粘贴网页 / Word 内容时转成 Markdown | 第一批 | 🚧 | Typora、Obsidian |
| R3 | AI 工具接入（MCP） | 第一批 | 🚧 | Bear 2.8、Obsidian Local REST API |
| R4 | `[[双链]]`、反向链接、重命名时更新链接 | 第二批 | 🚧 | Obsidian、Bear 2、Zettlr、Logseq |
| R5 | 拼写检查 | 第二批 | 🚧 | Typora、Obsidian、iA Writer |
| R6 | 版本历史（浏览、比较差异、回滚） | 第二批 | 🚧 | Obsidian File Recovery、iA Writer |
| R7 | 自定义主题 | 第二批 | 💡 | Typora、Zed |
| R8 | 写作目标与统计 | 第三批 | 💡 | Ulysses、Zettlr |
| R9 | 风格检查 | 第三批 | 💡 | iA Writer |
| R10 | 文件属性面板（frontmatter 表单化） | 第三批 | 💡 | Obsidian Properties |
| R11 | 借助 Pandoc 导出更多格式 | 第三批 | 💡 | Typora、Zettlr |
| R12 | 文献引用（BibTeX / Zotero / CSL） | 第三批 | 💡 | Zettlr |
| R13 | 模板与每日笔记 | 待验证 | 💡 | Obsidian |
| R14 | `#标签` 浏览 | 待验证 | 💡 | Bear、Obsidian |
| R15 | 源码模式多光标与列选择 | 待验证 | 🚧 | VS Code、Zettlr |
| R16 | Vim 键位 | 待验证 | 💡 | Obsidian、Zettlr |
| R17 | 更多图表类型（Mermaid 新图种、Graphviz 等） | 待验证 | 📝 | Yank Note |
| R18 | AI 来源标注 | 待验证 | 💡 | iA Writer 7 |
| R19 | 在 Plume 内与 AI 对话（ACP） | 待验证 | 🚧 | Zed、JetBrains |
| R20 | 支持 Debian / Ubuntu | 待验证 | 📝 | VS Code、Typora、Obsidian、Zed |
| R21 | 支持 macOS | 待验证 | 📝 | Zed、VS Code、Typora、Obsidian |
| R22 | 多端同步（Git、S3、WebDAV、同步盘冲突处理） | 待验证 | 🚧 | Obsidian Git、Remotely Save、Joplin |
| R23 | 导出排版设置（页码、章节页眉、纸张、分页、目录页码） | 第二批 | 📝 | Word、Typora |
| R24 | 标题编号、图表题注、交叉引用 | 第二批 | 📝 | Word、LaTeX |
| R25 | 拼音搜索 | 第一批 | 📝 | 同类开源编辑器 |
| R26 | 外部修改逐处选择 | 第一批 | 📝 | 同类开源编辑器 |
| R27 | 中文排版（中英文留白、段首缩进） | 第三批 | 📝 | 同类开源编辑器 |
| R28 | 图片裁剪、旋转、标注 | 第三批 | 📝 | 同类开源编辑器 |
| R29 | 附件拖入、`![[ ]]` 嵌入、CSV 表格 | 第三批 | 📝 | Obsidian |
| R30 | 只读锁 | 第三批 | 📝 | 同类开源编辑器 |
| R31 | 小改进合集（阅读位置、代码块标题、代码行说明、公式宏等） | 第三批 | 📝 | 同类开源编辑器 |
| R32 | 自动保存 | 第一批 | 📝 | 同类开源编辑器 |
| R33 | 文件树：自然排序、按时间排、多选、撤销 | 第一批 | 📝 | 同类开源编辑器 |
| R34 | 选中文字粘贴网址、双链悬停预览 | 第一批 | 📝 | 同类开源编辑器 |
| R35 | 启动保护、保留硬链接 | 第一批 | 📝 | 同类开源编辑器 |
| R36 | 图片改大小、对齐、并排、存到本地、清理 | 第二批 | 📝 | 同类开源编辑器 |
| R37 | 导出长图、直接打印 | 第二批 | 📝 | 同类开源编辑器 |
| R38 | 折叠标题小节 | 第二批 | 📝 | 同类开源编辑器 |
| R39 | 自定义快捷键 | 第二批 | 📝 | 同类开源编辑器 |
| R40 | 左右分屏 | 第三批 | 📝 | 同类开源编辑器 |
| R41 | 小功能合集二（书签、固定表头、命令行导出、待办汇总等） | 第三批 | 📝 | 同类开源编辑器 |
| R42 | 查看 Git 历史（单篇文档的历史、带分支连线的提交记录） | 待验证 | 🚧 | 同类开源编辑器、Obsidian Git |
| R43 | 时序图逐步播放 | 待验证 | 🚧 | 用户反馈 |
| R44 | 复制到微信公众号 | 第三批 | 🚧 | doocs/md |

**批次的含义**：

- 第一批：每天都会碰到的缺口，用户感受最明显。
- 第二批：补齐笔记类软件的基础能力。
- 第三批：强化"写作"这个卖点，做出差异化。
- 待验证：先收集用户反馈，确认有需求再排期。

批次不绑定具体版本号；同一批内部的顺序可以按开发资源调整。

---

## 3. 各项说明

每项的"现状"一栏来自 v0.5.2 的代码检索，不是逐项实测的结果。

### 第一批

#### R1 跨工作区全文搜索与替换

- **现状**：查找面板只搜当前文档（`RichDoc::search`）。命令面板可以按文件名打开文件，但不搜内容。
- **价值**：工作区本来就是一个文件夹，按内容找笔记是最高频的需求；Typora 1.13 还专门优化了搜索性能。
- **落地要点**：
  - 快捷键 `Ctrl+Shift+F` 打开 JetBrains 式的搜索浮层（和命令面板同一套外框与进出场动效），不加侧栏标签：上面搜索框，后面用图标切换区分大小写、全词、正则，替换是可展开的第二行；中间结果按文件分组；底部预览选中命中处的上下几行；方向键选择，回车跳转并复用定位闪烁。
  - 在后台线程扫描 `.md` 文件，忽略规则复用 `fs_watch` 的（`.git`、`node_modules`、`target` 等）。第一版可以每次都全量扫描，不建索引；等大工作区的实测数据出来，再决定要不要做增量索引（随 `fs_watch` 事件失效）。
  - 跨文件替换时：已打开的标签改内存文档，记入撤销；未打开的文件原子写回。保存策略与 R3 设计文档 6.4 节一致。
  - 搜索引擎和 R3 的 `search` 工具共用一套。
  - 顺带做：gpui-kit 1.0 的 `SearchMatcher::set_whole_word` 可以直接给现有查找面板加上"全词匹配"（见 [GPUI_KIT_1.0_UPGRADE_PLAN.md](archive/GPUI_KIT_1.0_UPGRADE_PLAN.md) 第 8 节），全局搜索也沿用同样的选项。

#### R2 粘贴网页 / Word 内容时转成 Markdown

- **现状**：剪贴板读取路径里没有处理 Windows 的 `HTML Format`（CF_HTML），从浏览器或 Word 复制的内容会丢失结构。升级到 gpui-kit 1.0 后，GPUI 0.3.0 的剪贴板（`vendor/gpui_platform_windows-0.3.0/src/clipboard.rs`）也只读纯文本、图片和文件列表三种格式，`ClipboardEntry` 里没有 HTML 这一类。
- **价值**：内容大量来自网页和 Word，这是同类编辑器最常被提的需求之一。
- **落地要点**：
  - 在 Plume 自己的 `platform` 层直接用 Win32 读取 `HTML Format`（`Cargo.toml` 已经启用 `Win32_System_DataExchange`）。**不要去改 vendor 里的 GPUI 剪贴板**，否则以后每次升级 GPUI 都要多搬一个补丁。
  - 截取其中的 `StartFragment`…`EndFragment` 片段，把 HTML 转成 Markdown：标题、列表、表格、链接、代码、引用、粗体斜体。
  - 现有的 `markdown/html_ast.rs` 是面向 HTML 块渲染的轻量解析器，可以评估能否复用；不行就单独写一个转换器。
  - 清理 Word 特有的样式和 `mso-` 属性。
  - 图片：data URI 和本地图片走媒体库，去重后按日期归档；远程图片默认保留原链接。
  - 提供 `Ctrl+Shift+V` 粘贴为纯文本；设置里可以关闭"粘贴时转换"。

#### R3 AI 工具接入（MCP）

- **现状**：AI 工具现在只能直接改磁盘文件，Plume 靠 `fs_watch` 重新加载。Plume 不知道是谁改的、改了哪里，也不能按步撤销。
- **价值**：在 Codex、Claude Code、Antigravity 等工具的对话里直接操作 Plume 文档，并且在 Plume 里实时看到改动、随时撤销。
- **落地要点**：详见 [AGENT_MCP_DESIGN.md](design/AGENT_MCP_DESIGN.md)。**前置条件**是修改热更新的 `.old` 备份文件命名，否则常驻的 MCP 进程会让热更新失败（见该文档 8.3 节）。
  - 界面不加侧栏标签、不放顶栏胶囊：AI 的改动在正文里就地审阅（块标记加底部审阅条，保留 / 撤销 / 逐处跳转，进度和确认请求也在审阅条上），活动放在可收起的右侧 AI 面板（见设计文档第 7 节）。

### 第二批

#### R4 `[[双链]]`、反向链接、重命名时更新链接

- **现状**：已实现，未发布。做法和没做的部分见 [LINKS_SPELLING_HISTORY_DESIGN.md](design/LINKS_SPELLING_HISTORY_DESIGN.md)。
- **落地要点**：
  - 语法：`[[文件名]]`、`[[文件名#标题]]`、`[[文件名|显示文本]]`。输入 `[[` 时弹出文件名补全，复用斜杠菜单和 Emoji 补全的浮层。
  - 反向链接放在大纲页底部，是可折叠的一节，默认收起，没有就不显示；侧栏仍是“大纲 / 文件”两栏。链接关系和 R1 共用扫描。
  - 重命名或移动文件时，提示是否更新其他文档里的链接，包括普通的 Markdown 相对链接。
  - 兼容性：wikilink 不是 CommonMark 标准，导出 HTML / PDF / Word 时要转成普通链接。

#### R5 拼写检查

- **现状**：已实现，未发布，默认关闭。做法和没做的部分见 [LINKS_SPELLING_HISTORY_DESIGN.md](design/LINKS_SPELLING_HISTORY_DESIGN.md)。
- **落地要点**：
  - 使用 Windows 8 起系统自带的 `ISpellChecker`（`Win32::Globalization` 加 `Win32::System::Com`），不打包词典。
  - 只检查正文，跳过代码、公式、链接地址、HTML；中日韩文字不检查。
  - 在后台线程按块检查，只处理视口附近的块；右键菜单提供建议词和"加入词典"。

#### R6 版本历史

- **现状**：已实现，未发布。做法和没做的部分见 [LINKS_SPELLING_HISTORY_DESIGN.md](design/LINKS_SPELLING_HISTORY_DESIGN.md)。`storage/recovery.rs` 的恢复快照只存**未保存内容**，用于崩溃恢复，和版本历史分开。
- **落地要点**：
  - 每次保存时，在 `%APPDATA%/Plume/history/` 下记录一个版本：按内容哈希去重、做压缩；按时间和数量两种上限清理。
  - 界面：版本列表加差异视图，差异按块级比较，复用 R3 的块匹配算法；可以回滚，回滚本身也记为一步撤销。
  - 工作区本身是 Git 仓库时，可以考虑直接读 Git 历史（放到后续）。

#### R7 自定义主题

- **现状**：README 的"暂不支持"里列了自定义 CSS 主题和排版预设；配色在 `ui/theme.rs` 里写死。
- **落地要点**：
  - GPUI 不认 CSS。参照 Zed，用 JSON 或 TOML 定义主题：颜色、字体、字号、行高、段间距、代码配色。放在 `%APPDATA%/Plume/themes/`，修改后实时生效。
  - 导出的 HTML / PDF 支持叠加用户自己的 CSS，这一步可以先做，成本低。
  - 内置两三套排版预设，比如"紧凑"和"书籍"。

### 第三批

#### R8 写作目标与统计

- **现状**：已经能统计字数、字符数、行数（`DocStats`），但不保存，也不展示历史趋势。
- **落地要点**：每篇文档可以设目标字数或截止日期（存在 frontmatter 或本地元数据里，可选）；在顶栏或状态栏显示进度；每天写了多少字记到本地，用热力图展示。

#### R9 风格检查

- **参考**：iA Writer 的 Style Check 会标出冗词、套话和重复用词；从 8.2 版起支持中文。
- **落地要点**：规则表放在本地，可以编辑；只做提示，不自动改。中文需要分词，这是主要难点，先评估纯 Rust 分词库对体积和内存的影响。国内同类产品很少做这个，有差异化价值。

#### R10 文件属性面板

- **现状**：frontmatter 已经能解析，是一个独立块（`RichBlock::Frontmatter`），以 YAML 原文的形式编辑。
- **落地要点**：把常见字段（title、tags、date、自定义键值）显示成可编辑的表单；保存时只改动被修改的字段，其余 YAML 原样保留，包括注释和顺序。

#### R11 借助 Pandoc 导出更多格式

- **落地要点**：检测到系统装了 `pandoc` 时，导出菜单里多出 EPUB、LaTeX、ODT、reStructuredText 等格式；没装时不显示。Plume 不打包 Pandoc。

#### R12 文献引用

- **落地要点**：读取 BibTeX / CSL JSON 文献库（可以从 Zotero 的 Better BibTeX 插件导出）；输入 `[@` 时补全引用键；导出时按 CSL 样式生成参考文献，可以借助 R11 的 Pandoc 处理。目标用户是学术写作者，比较小众，所以放在本批的最后。

#### R44 复制到微信公众号

- **现状**：复制出去的只有 Markdown 或纯文本，粘进公众号编辑器没有样式。
- **价值**：公众号是中文写作最常见的发布渠道之一，排版工具大多是网页，要先把内容搬过去。
- **落地要点**：
  - 纯 Rust 在后台生成带内联样式的 HTML（`src/export/wechat/`），和纯文本一起写进剪贴板，不用浏览器内核。公众号编辑器的限制和对应办法写在 `mod.rs` 开头。
  - 样式依 [DESIGN.md](DESIGN.md)，和导出网页同一套，始终浅色。
  - 只管复制，不登录账号、不调用公众号接口。

### 待验证

| 编号 | 功能 | 说明 |
| :--- | :--- | :--- |
| R13 | 模板与每日笔记 | 从模板目录新建文档；一键打开今天的日记（按日期命名） |
| R14 | `#标签` 浏览 | 识别正文里的 `#标签` 和 frontmatter 的 tags 字段，侧栏按标签筛选；依赖 R1 的扫描 |
| R15 | 源码模式多光标与列选择 | 只做源码模式；所见即所得模式下多光标的成本很高。已实现，未发布：用 gpui-kit 1.2 源码编辑器自带的动作，按键绑在 `editing/keymap.rs`，清单见设置页「快捷键」的编辑标签 |
| R16 | Vim 键位 | 只做源码模式；需求小众 |
| R17 | 更多图表类型 | 已有 Mermaid，14 种模板和另存为图片已实现，未发布；Graphviz（DOT）有纯 Rust 实现的可能，PlantUML 依赖 Java，不适合。Mermaid 还缺的图种和要修的问题见 [MERMAID_DIAGRAMS_DESIGN.md](design/MERMAID_DIAGRAMS_DESIGN.md) |
| R18 | AI 来源标注 | 区分自己写的和粘贴或 AI 生成的文字；标注放在文件末尾，参考 iA Writer 7 的格式 |
| R19 | 在 Plume 内与 AI 对话（ACP） | R3 的第二期，可以完整显示 AI 的计划和每一步进度；见 [AGENT_MCP_DESIGN.md](design/AGENT_MCP_DESIGN.md) 第 13 节，完善方案见 [ACP_CLIENT_DESIGN.md](design/ACP_CLIENT_DESIGN.md) |
| R20 | 支持 Debian / Ubuntu | GPUI 自带 Linux 后端，补桩函数后已通过类型检查，但还没有在 Linux 上运行过；见 [LINUX_SUPPORT_DESIGN.md](design/LINUX_SUPPORT_DESIGN.md) |
| R21 | 支持 macOS | 与 R20 共用平台层，建议排在它之后；需要一台 Mac 和付费的 Apple 开发者账号；见 [MACOS_SUPPORT_DESIGN.md](design/MACOS_SUPPORT_DESIGN.md) |
| R22 | 多端同步 | 用户自备存储，没有 Plume 账号和服务器；手动触发，不在后台联网。冲突时两份都留。已实现，未发布；见 [SYNC_DESIGN.md](design/SYNC_DESIGN.md) |
| R42 | 查看 Git 历史 | R22 的延续。版本历史里有单篇文档的 Git 历史，同步浮层里有提交记录和分支连线。只看，不做切换分支、变基等操作。已实现，未发布；见 [GIT_HISTORY_DESIGN.md](design/GIT_HISTORY_DESIGN.md) |
| R43 | 时序图逐步播放 | Mermaid 时序图在 F5 放映和导出的 HTML 里一步步播放，按分支切换不同情况；编辑区、F5 放映和导出 HTML 都已实现，未发布，等 Windows 实机验证，见 [SEQUENCE_PLAYBACK_DESIGN.md](design/SEQUENCE_PLAYBACK_DESIGN.md) |

### 写作与排版增强（R23–R31）

2027-01-01 调研同类开源项目后追加，完整方案见 [WRITING_AND_EXPORT_DESIGN.md](design/WRITING_AND_EXPORT_DESIGN.md)。

| 编号 | 功能 | 说明 |
| :--- | :--- | :--- |
| R23 | 导出排版设置（页码、章节页眉、纸张、分页、目录页码） | PDF 现在固定 A4、没有页码。用页面样式生成页码和页眉，目录页码分两遍导出；同时修正长表格前面留白 |
| R24 | 标题编号、图表题注、交叉引用 | 编号只在显示和导出时计算，不写进正文；引用存成普通链接 |
| R25 | 拼音搜索 | 文件名、标题、命令支持首字母和全拼，不用于正文全文搜索 |
| R26 | 外部修改逐处选择 | 复用同步的合并界面，没选中的那一份存进版本历史 |
| R27 | 中文排版（中英文留白、段首缩进） | 不改原文。导出可以直接做，编辑区先试做 |
| R28 | 图片裁剪、旋转、标注 | 默认保存副本；画图部分复用白板 |
| R29 | 附件拖入、`![[ ]]` 嵌入、CSV 表格 | 附件复制到 `assets/`；嵌入和 CSV 只读显示 |
| R30 | 只读锁 | 状态存在本机，不改文件；AI 工具也不能改 |
| R31 | 小改进合集（阅读位置、代码块标题、代码行说明、公式宏等） | 每项独立，可以穿插着做 |

### 日常功能补齐（R32–R41）

2027-01-02 把同类编辑器的全部更新记录逐项核对后追加，完整方案见 [EVERYDAY_FEATURES_DESIGN.md](design/EVERYDAY_FEATURES_DESIGN.md)。

| 编号 | 功能 | 说明 |
| :--- | :--- | :--- |
| R32 | 自动保存 | 现在只有恢复快照，文件要手动保存。默认关；自动保存的版本要合并，不挤掉版本历史；排在 R26 之后 |
| R33 | 文件树：自然排序、按时间排、多选、撤销 | “第2章”排在“第10章”前；删除和移动可以撤销 |
| R34 | 选中文字粘贴网址、双链悬停预览 | 不联网抓网页标题 |
| R35 | 启动保护、保留硬链接 | 一打开就崩溃的文档不再拖垮每次启动 |
| R36 | 图片改大小、对齐、并排、存到本地、清理 | 改过的图片才写成 HTML，清理时只移到回收站 |
| R37 | 导出长图、直接打印 | 复用导出 HTML 和 WebView2 |
| R38 | 折叠标题小节 | 状态存在本机，不写进文件 |
| R39 | 自定义快捷键 | 先把按键和清单统一成一张命令表 |
| R40 | 左右分屏 | 先做右侧只读参照，再看要不要两边都能编辑 |
| R41 | 小功能合集二（书签、固定表头、命令行导出、待办汇总等） | 每项独立 |

---

## 4. 已经具备、不列入路线图的

调研中同类产品的这些功能，Plume 已经有了，记在这里避免重复评估：

- 命令面板按文件名或最近文件打开（Obsidian 的快速切换器）
- 格式工具栏（Typora 1.14 新增的浮动工具栏）
- 字数统计、大纲、专注模式、打字机模式
- 演示模式、白板、Mermaid、数学公式
- HTML / PDF / Word 导出
- 文件被外部修改后自动重新加载，以及崩溃恢复

---

## 5. 不做或暂缓

| 功能 | 参考 | 原因 |
| :--- | :--- | :--- |
| 数据库视图 | Obsidian Bases | 太重，偏离轻量编辑器的定位 |
| 实时协作 | Notion | 需要账号和服务器，违反纯文件、无账号的原则。多台电脑之间的同步见 R22 |
| 插件系统 | Obsidian、Zed（WASM 扩展） | 长期有价值，但它是架构层面的决定（API 稳定性、沙箱、对性能的影响），需要单独立项，不和功能项一起排期 |
| 内置 AI 写作（调用模型 API） | MarkFlowy、Yank Note | 和离线、无账号的定位冲突。AI 能力改为通过 R3 和 R19 接入外部工具 |
| 增量更新 | — | README 已经列为暂不支持，和本路线图无关 |

---

## 6. 维护方式

- 某项开工时，状态改为 🚧，并在"说明"里链接设计文档或 PR。
- 发布后状态改为 ✅ 并注明版本号；`CHANGELOG.md` 和 `CHANGELOG.zh-CN.md` 照常记录。
- 新的调研结论直接追加编号（R20、R21……），已有编号不复用，删掉的项也不重新分配编号。
- 建议每发布一个大版本，回顾一次批次划分。

---

## 参考

- [Typora What's New 1.13](https://support.typora.io/What's-New-1.13/) · [Typora 1.14](https://support.typora.io/What's-New-1.14/)
- [Obsidian 1.9.0](https://obsidian.md/changelog/2025-05-21-desktop-v1.9.0) · [Obsidian 1.10.0](https://obsidian.md/changelog/2025-10-01-desktop-v1.10.0/)
- [Star History：Standalone Markdown Editor（2026 年 5 月）](https://www.star-history.com/blog/standalone-markdown-editor) · [Yank Note](https://github.com/purocean/yn) · [Ferrite](https://github.com/OlaProeis/Ferrite)
- [Zettlr 引用文档](https://docs.zettlr.com/en/academic/citations) · [Zettlr 功能](https://www.zettlr.com/features)
- [iA Writer 版本历史](https://ia.net/writer/support/help/version-history) · [iA Writer Style Check](https://ia.net/writer/support/editor/style-check)
- [What's new in Bear 2](https://bear.app/faq/whats-new-in-bear-2/) · [Bear 2.8](https://blog.bear.app/2026/04/bear-2-8-bearcli-claude-connector-and-mcp-server/)
- [Zed: Agent Client Protocol](https://zed.dev/acp)
