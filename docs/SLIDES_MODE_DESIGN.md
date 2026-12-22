# 演示（PPT）模式：调研与试做方案

> 目标：写好的 Markdown 文档不用另做 PPT，直接全屏逐页播放，用于小型汇报。
> 基线：`main` 之后的 `feat/whiteboard`（含 `dbb914e` 专注模式套件 `chrome/immersive.rs`，其注释已预留「以后的演示模式」）。
> 本文是方案，未写代码。标「待验证」的地方要先做一个小试验（spike）确认可行性，结论会改变工作量估计。

## 决策

### 已确定

| 决策点 | 结论 |
| :--- | :--- |
| **分页规则** | **自动规则**：`---` 一定分页；另外 H1、H2 各开新页；连续的标题（中间没有正文）放在同一页；第一个标题之前的内容单独成封面页。Frontmatter 里写 `slides: hr` 或 `slides: headings` 可以改成只认分割线或只按标题 |

### 待确认（未表态时按推荐默认做）

| 决策点 | 推荐默认 | 备选 |
| :--- | :--- | :--- |
| 播放时能否编辑 | **只读**，Esc 退出后回到原来的光标和滚动位置 | 允许边播边改（复杂度高，汇报场景用处不大） |
| 画布 | **固定 16:9 逻辑画布**，等比缩放、四周留黑边，换显示器版式不变 | 铺满窗口、随窗口比例重排 |
| 演讲者备注语法 | `<!-- note: ... -->` 注释（编辑区照常显示源码，播放时隐藏） | 段首 `^`（Deckset）：和 Plume 的 `^上标^` 冲突，不建议 |
| 快捷键 | **F5 从头播放，Shift+F5 从当前页播放**（PowerPoint 习惯）；F11 仍是专注模式 | — |

## 业界做法对比

| 工具 | 分页 | 逐步显示 | 备注 / 演讲者视图 | 导出 |
| :--- | :--- | :--- | :--- | :--- |
| Marp | `---`（frontmatter 之后） | 无 | 注释作备注 | HTML / PDF / PPTX |
| Slidev | `---`，每页可带 frontmatter（layout 等） | `v-click` / `v-clicks` | 每页最后一个注释是备注；演讲者模式可在另一窗口或手机上 | PDF / PNG / PPTX |
| Obsidian 核心 Slides | `---`（前后要空行，行尾多一个空格就不算分页） | 无 | 无 | 无（社区插件 Advanced Slides 有） |
| Notion 演示模式 | 分割线；页面标题自动做封面 | 无 | 不支持 | 无 |
| Dropbox Paper | 自动分页，可用 `---` 手动指定 | — | — | — |
| Quarto（reveal.js） | 默认 `##` 开新页、`#` 做章节页；`slide-level: 0` 只认分割线 | `incremental` 列表、`. . .` 停顿 | `.notes` 块；演讲者视图含下一页、计时器 | HTML / PDF / PPTX |
| iA Presenter | `---` 分页；导入时按标题自动分页；连续标题留在同一页 | — | **普通段落默认是讲稿**，缩进的段落才上屏 | — |
| Deckset | `---` | `build-lists` | 段首 `^` 是备注 | PDF |
| presenterm（Rust，终端） | `<!-- end_slide -->`，可选开启 `---` 简写 | `<!-- pause -->`、`incremental_lists` | `<!-- speaker_note: -->`，另开一个终端显示 | PDF / HTML |

结论：

- 分页几乎都认 `---`；面向「普通文档直接播放」的工具（Paper、Quarto、iA Presenter 导入、Capacities）会再加上按标题自动分页。Plume 的用户平时就是写文档，**不加任何标记也能播放**最要紧，所以推荐自动规则。
- 逐步显示和演讲者视图是进阶功能，小型汇报不是刚需，放在后期。
- 业界多用 HTML/WebView 渲染（reveal.js、Vue），Plume 不该这样做：要占内存，而且编辑区里原生渲染的 Mermaid、公式、白板、代码高亮在 WebView 里得再做一遍。

## 渲染路线

| 路线 | 做法 | 优点 | 代价 |
| :--- | :--- | :--- | :--- |
| **A. 复用编辑区（推荐试做）** | 在 `render_wysiwyg_document` 里把当前页以外的块全部隐藏（复用现有的 `hidden_blocks` 机制），关闭编辑交互，按画布放大 | 所有块类型（Mermaid、公式、白板、表格、代码、图片、提示块、HTML）原样复用；不用 WebView2；改动集中 | 编辑区和编辑状态耦合很深，要加一个「演示中」开关，见下面的验证项 |
| B. 独立的 SlideView | 把单块渲染从约 1150 行的 `render_wysiwyg_document` 里拆出来，演示视图单独排版 | 版式自由；以后可以放进第二个窗口 | 先要大规模重构编辑区渲染 |
| C. HTML + WebView2 | 复用 `export/html.rs` 生成网页播放 | 实现最快 | 违背省资源的原则；播放时多一个 WebView2 进程 |

试做走路线 A。如果后来确实需要演讲者视图放在第二个窗口，再考虑往 B 演进。C 只用于「导出」，不用于播放。

### 路线 A 的验证项（试做前先确认）

1. **键盘**：根节点已经有一个 `capture_key_down`（`src/workspace/mod.rs`，菜单开着时用它抢先处理方向键、回车、Esc），演示模式在同一处、捕获阶段接管 ←/→/↑/↓、Space、Enter、Backspace、PageUp/PageDown、Home/End、B/W、Esc，编辑器收不到这些键。翻页笔发的就是 PageUp/PageDown（有的还发 F5、Esc、B），能直接用。注意 PageUp/PageDown 现在被 Ctrl+PageUp/PageDown（切换标签）和滚动翻页占用，演示中要优先处理。
2. **鼠标**：编辑区各文件里有约 70 处鼠标或点击处理（放光标、块手柄、悬停按钮、右键菜单）。不逐个关闭，而是在画布上盖一层透明的输入层，吞掉所有鼠标事件，自己处理「单击下一页、滚轮翻页」。代价是视频卡片在演示中不能点播放（以后再开个口子）。
3. **缩放**：编辑器缩放 `ZoomState.factor` 限制在 0.50–2.00，而全屏放映常常需要 2 倍以上，而且不该受用户的字号偏好影响、也不该弹出缩放浮条。演示中的「字号 × 缩放」要单独算：基准是 1280×720 逻辑画布上约 28px 的正文，再乘画布缩放比。`proportional_col_max_width` 的等比思路可以照搬，但不走 `self.zoom`。
4. **版式常量**：正文列写死了 `min_h(620)`、`pt(32)`、底部留白、116px 的左右手柄区。演示中这些都要变成参数（手柄区为 0、上下居中）。
5. **缩到放下与重排闪烁**：缩小字号会让文字重新换行，测量缓存也会失效，可能露出一帧未排好的画面。做法：新页先以透明度 0 排版，测量收敛（一般 1–2 帧）后再淡入，正好和翻页过渡合在一起。每一页的缩放比按「页 + 窗口尺寸」缓存。
6. **进出还原**：进入时记下滚动位置、光标和选区，退出时还原；进入时关掉段落聚焦（F8）的变暗效果，以及打字机模式的居中。

## 分页规则的边界情况

分页函数不直接处理 `RichDoc`，而是处理一串中性的块类型（标题级别 / 分割线 / 隐藏块 / 普通块 / details 组）。`RichDoc` 和导出用的 markdown-rs AST 各写一个映射，**屏幕上播放和导出 PDF 的分页才能保持一致**。

| 情况 | 处理 |
| :--- | :--- |
| Frontmatter | 不上屏；可放演示配置（`slides: auto / hr / headings`、页码开关等） |
| 第一个标题之前的内容 | 单独成一页（封面）；为空就跳过 |
| 连续的标题，中间没有正文 | 合成一页（iA Presenter 的规则），避免出现空的章节页 |
| `---` 紧跟在一行文字下面 | 在 Markdown 里这是 setext 二级标题而不是分割线，解析阶段已经处理好；文档里注明「分页线前要空一行」 |
| 多块 `<details>` 组跨在分页处 | 整组当作一个整体，分页点移到组的后面 |
| `[TOC]` | 照常渲染，正好做「目录页」 |
| 链接定义、脚注定义 | 不上屏（脚注定义以后可以收集到当页底部） |
| 没有标题也没有分割线 | 试做阶段整篇算一页；第 1 期改为按测量高度自动分页（只在块与块之间断开） |
| 单个表格或代码块缩到最小（70%）仍放不下 | 页内可用滚轮滚动，右下角显示一个提示；不切断块 |

## 试做范围（第 0 期）

**你会看到什么**：按 F5，窗口进入系统全屏，文档按上面的规则分成多页，每次只显示一页。内容放大后居中显示在 16:9 的画布里，样式和编辑区完全一样（H1/H2 的下划线、卡片背景都还在，没有专门设计的版式）。没有光标和块手柄。右下角显示「3 / 12」，底部有一条很细的进度条。←/→、翻页笔、单击、滚轮都能翻页，Esc 退出并回到原来的位置。

**改动面**：

- `chrome/immersive.rs`：`ImmersiveKind` 增加 `Present`（需要系统全屏，退出图标、提示语单独配置），复用现成的外框收起、顶栏浮现、Esc 处理。
- 新增 `workspace/present/`：分页函数及单元测试、演示状态（当前页、每页缩放比缓存、进入前的位置）、按键处理、输入层、页码和进度条。
- `editor_view/mod.rs`：增加一个「演示中」开关：并入隐藏块、去掉手柄区和光标、换用演示的字号和列宽参数、上下居中。
- 入口：更多菜单「演示」（图标 `presentation`）、命令面板、F5 / Shift+F5，加中英文文案。

**怎么验证**：

- 分页函数的单元测试覆盖上表的每一种情况；`cargo test`、`cargo clippy --all-targets` 无新增告警。
- 在后台启动隔离实例（`USERNAME=plumetest`、`APPDATA` 指向草稿目录），往窗口投递按键消息翻页，用 PrintWindow 截图检查：封面、普通页、带 Mermaid/公式/大表格的页、缩到最小的页、退出后的位置还原。不用 computer use。
- 内存：播放一份带图的文档，对比编辑时的私有内存和 GPU 内存，应该基本持平。

### 第 0 期完成情况（2026-12-11，分支 `feat/slides-mode`）

已做完并在后台实例上截图确认：

- F5 从头放、←/→/End/Home 翻页、单击/右键翻页、滚轮一格一页；
- 封面、普通页、表格、公式、代码块（字号随页放大）、Mermaid（随页放大、重新光栅化，卡片操作按钮隐藏）；
- 放不下自动缩小、缩到 0.6 仍放不下则顶端对齐，滚轮只在页内滚动、滚到头也不翻页（防误触），页底提示「单击或按 → 翻页」；
- 命令面板「从当前页开始演示」；Esc 退出后外框、侧栏、光标、视图模式都还原；源码模式进入、退出后回到源码模式；
- 放映中打开顶栏菜单再关掉，Backspace、Enter、打字都不改文档；放映中从菜单切到源码模式会结束放映。

- 滚轮/触控板：连续的一串滚动算一次手势，一次最多翻一页（触控板一划加惯性只翻一页；代价是飞快连拨滚轮也只翻一页）；
- 画笔（P）、激光笔（K）、橡皮擦（E）、清除本页笔迹（Delete）、V 或 Esc 放下工具（再按 Esc 才退出）。画布底部留一条工具条：左边工具、中间长页滚动提示、右边页码；内容只排在它上面，工具永远不挡内容。工具平时半透明，指针移上去全亮；一进放映工具旁带 5 秒提示。
- 弹簧过渡（`ui::motion` 的阻尼弹簧，系统「减少动态效果」时直接到位）：进放映时整页从黑场淡入、内容轻轻升上来；换页时新一页内容从右边（往前翻从左边）滑进并淡入，略冲过头再回位；纸面、底部工具条不动，不闪黑；进度条长度也弹过去。动画等这一页排好（缩放比定下来）才开始；刚进放映窗口切全屏导致画布变尺寸时进场动画重来。GPUI 不支持任意元素缩放，所以没做缩放类过渡。
  光标也用白板那套工具光标（画笔、激光笔、橡皮擦图标）：白板窗口钩子里换光标那一步改为只看有没有设工具光标，触屏拦截仍只在白板会话时开。
  画法复用白板：一笔就是白板的笔迹元素（磨圆、线宽比例、橡皮擦命中都一样），激光用白板的采样、淡出、按笔分段和尖尾轨迹形状（`laser_shape`，白板自己也改用它）。
  白板画进位图，演示时改由 GPUI 直接画矢量路径（描边用同一个 tiny-skia 描边算法）：不必每动一下就重画、上传整页位图，笔迹再长也跟手。
  笔迹按页保存、翻回来还在，长页里跟着内容滚动；只在本次放映有效，不写进文档。

没验证到或还没做：

- 真实触控板：只用模拟的 WM_MOUSEWHEEL 验证过，真机两指滑动还要实际试；
- 画笔只有一种颜色和粗细；

- Shift+F5、Shift+空格：后台投递的按键带不上 Shift（gpui 从系统按键状态读修饰键），只验证了它们调用的同一函数；
- 黑边：测试屏正好 16:9，非 16:9 屏上的留黑边没走到；
- 白板卡片还没跟着放大；
- 放映中打开着的顶栏菜单按 F5 时菜单不会自动关；
- 内存对比还没做。

## 后续阶段（试做通过后再定）

- **第 1 期：好看、好用。** 版式：只有标题的页居中做章节页，封面页单独排版，单张图片的页铺满画布。翻页淡入过渡（遵守系统的「减少动画」）。G 键打开全部页的缩略总览。B/W 键黑屏、白屏。鼠标 2 秒不动自动隐藏。预先解码下一页的图片，避免翻页时图片才冒出来。编辑区左侧用淡色标出每页的起点，方便写的时候控制分页。
- **第 2 期：逐步显示与备注。** `<!-- pause -->` 和 frontmatter `incremental: true` 让列表逐条出现；`<!-- note: -->` 备注加上计时器，在同一窗口按 S 键切换显示。
- **第 3 期：导出 PDF。** 一页一张 16:9，复用 `printing.rs` 的 WebView2 打印管线（已经能设置纸张宽高），分页规则和播放共用。

### 未验证、暂不承诺的

- **演讲者视图放在第二个窗口或显示器**：还没确认另一个窗口能否渲染同一份文档（`MarkdownWorkspace` 是每个窗口的根视图），很可能需要先走路线 B。
- **导出 PPTX / PNG**：原生离屏渲染成图片尚无现成能力。可以参考 DOCX 导出的做法写 PPTX，但可编辑程度和工作量都要单独评估。
- **调研缺口**：飞书文档、Craft、Gamma 的演示模式没有查到可靠资料，没有写进对比表。

## 资料来源

- Slidev：[Markdown 语法](https://sli.dev/guide/syntax)、[功能综述](https://snyk.io/blog/slidev-101-coding-presentations-with-markdown/)
- Marp / Marpit：[指令](https://marpit.marp.app/directives)、[Marp 指令](https://marp.app/docs/guide/directives)
- presenterm：[基础](https://mfontanini.github.io/presenterm/guides/basics.html)、[注释命令](https://mfontanini.github.io/presenterm/features/commands.html)
- Obsidian：[Slides 核心插件](https://obsidian.md/help/plugins/slides)、[行尾空格导致不分页](https://forum.obsidian.md/t/putting-a-space-after-causes-slides-not-to-be-separated/3370)
- Notion：[Presentation mode](https://www.notion.com/help/presentation-mode)
- Dropbox Paper：[演示模式](https://help.dropbox.com/zh-cn/view-edit/presentation-mode)
- Quarto：[Revealjs 演示](https://quarto.org/docs/presentations/revealjs/)、[放映](https://quarto.org/docs/presentations/revealjs/presenting)
- iA Presenter：[Markdown 指南](https://ia.net/presenter/support/basics/markdown)、[导入](https://ia.net/presenter/support/story/import)
- Deckset：[Markdown 文档](https://docs.deckset.com/markdownDocumentation.html)、[配置命令](https://docs.deckset.com/English.lproj/Customization/01-configuration-commands.html)
- Capacities：[Presentation mode](https://docs.capacities.io/reference/presentation-mode)
