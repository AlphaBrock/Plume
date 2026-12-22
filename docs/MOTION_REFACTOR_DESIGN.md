# Plume 交互动效重构设计方案与工程留痕

> 版本基线：Plume v0.4.4（Rust 2024 + GPUI 0.3 / `gpui-kit 0.12.0`，目标平台 Windows 10/11）
>
> 分支与提交：`feat/motion-refactor`（代码落地提交 `31e7071`，基线 `main@d89762c`）
>
> 状态：**已全量落地并通过验证**（44 个文件重构，`cargo check` / `cargo clippy` 改动文件零告警，576 个单元测试全部通过）。本文档用于完整记录调研结论、最终物理参数、全仓改造落点及实测踩坑经验，便于后续迭代查阅。

---

## 1. 背景与技术边界

### 1.1 参考来源与技术栈边界

本次重构参考 Apple HIG 动效语言与开源项目 `bilalgursen/liquid-glass` 的交互编排思想：

- `liquid-glass` 本身基于 **React 19 + Tailwind CSS v4 + WebGL2**（通过离屏采样整页 DOM + CSS `transform: scale` / `filter: blur` 实现折射与形变），无法直接复用 TSX/Shader 源码；
- 当时没有记下参考的是哪个版本，按本机克隆时间推断是提交 `7780238`；
- 但它沉淀的 **弹簧物理分层、Traveling Lens 滑动指示器、Presence 双速进退场、方向同源展开、橡皮筋越界阻尼、表单校验轻颤** 完全可以基于 GPUI 原生能力移植到 Plume。

### 1.2 重构前诊断（6 个核心短板）

| 序号 | 现状问题 | 改造前典型位置 | 用户主观感受 |
| :--- | :--- | :--- | :--- |
| 1 | **仅有进场，缺少退场与可打断反向衔接** | `chrome/menu.rs`、`more_menu.rs`、`command_palette.rs`、`find_panel.rs` | 打开顺滑，关闭 1 帧蒸发，像半成品 |
| 2 | **全仓单一“淡入 + 下移”，无方向归属感** | `src/ui/motion.rs` | 左侧菜单、上方浮动条、底部提示机械往下掉，缺少锚点空间因果 |
| 3 | **缺少 Traveling Lens 滑动指示器** | `nav_rail.rs`、`sidebar_view.rs`、`tabs/bar_view.rs`、`more_menu.rs`、`present/mod.rs` | 切页、切标签、滚大纲、切工具时高亮块瞬移硬跳 |
| 4 | **依赖 Taffy 边距做位移，触发每帧重排与像素阶梯** | 早期 `.mt()` / `.ml()` 动画包装 | 动画期间整树重排、像素取整导致肉眼掉帧卡顿 |
| 5 | **异步冷启动与远程拉取缺少过渡层** | `ops/file_ops.rs`（大文档冷启动）、`ops/whiteboard_ops.rs`（无缓存图床白板） | 点击后干等数百毫秒再硬切，缺少即时响应感 |
| 6 | **编辑区与全屏细节断层** | 弹窗默认 `SlideDown` 大幅滑落、灯箱全屏 1 帧滞后割裂、回车新行无展开过渡、白板面板参数割裂 | 全局手感不统一，局部割裂明显 |

### 1.3 GPUI 原生渲染通道与底牌

GPUI 0.3 元素层不提供 CSS `transform: scale()` 与 `filter: blur()`，但具备 5 条零成本高性能原生通道，且 `gpui-kit 0.12.0` 内置 `base::motion` 原语：

1. **`window.with_element_offset(Point<Pixels>, ...)`**：在 `prepaint` 阶段施加亚像素级 GPU 偏移，**完全不触发 Taffy Flexbox 重排**，且点击命中区（hitbox）与辅助功能坐标自动随动；
2. **`canvas` paint 阶段直接 `window.paint_quad(...)`**：用于高频滑动的 Traveling Lens（如多文档标签蓝条），绘制期直接读取实时滚动偏移，零布局成本；
3. **`gpui_kit::base::motion::{spring, MotionReveal, Keyframes}`**：按 `ElementId` 跨帧保留位置与速度，`MotionReveal` 自动测高并裁剪展开；
4. **`DialogEntrance::FadeSlide`**：`gpui-component` 原生居中短距淡入模式，替代默认的 `SlideDown`；
5. **`cx.reduce_motion()`**：全局自动尊重操作系统“减少动态效果”辅助功能设置。

---

## 2. 统一动效架构与最终物理参数

### 2.1 架构总览

```mermaid
flowchart TD
    subgraph Engine["统一动效引擎 src/ui/motion.rs + src/ui/theme.rs"]
        Params["分级弹簧预设<br/>临界阻尼(菜单/浮层/视图/退场/滚动)<br/>轻弹性(Lens/控件/看图还原/白板/PPT)"]
        GPU["零重排亚像素偏移层<br/>MotionOffset / SpringSlide (dt限幅 + OnceLock缓存)"]
        Lifecycle["状态与微交互原语<br/>OverlayPresence / reveal_vertical / stagger_enter<br/>shake_offset_px / rubber_band"]
        ThemeSync["Theme::motion 令牌注入<br/>同步驱动 gpui-kit Switch / TabBar / Dialog"]
    end

    Params --> GPU
    Params --> Lifecycle
    Params --> ThemeSync

    GPU --> Menus["全仓下拉菜单与浮层<br/>零反向弹回"]
    GPU --> Views["视图/标签/模式切换 & 回车新行"]
    Lifecycle --> Lenses["Traveling Lens 滑动胶囊<br/>导航/标签/大纲/页宽/演示工具栏"]
    Lifecycle --> AsyncUX["异步即时过渡层<br/>大文档冷启动骨架 / 远程白板加载层"]
    Params --> Fullscreen["灯箱全屏锁步 + 弹簧缩放/还原"]
```

### 2.2 最终落地弹簧参数表（`src/ui/motion.rs`）

> **核心手感原则（经 3 轮真机实测收敛）**：
> - **“灵动果冻感”只放在适合弹性的水平胶囊、控件滑块、画布缩放与橡皮筋越界处**；
> - **所有锚定下拉菜单、浮层、查找/命令面板、文字页面切换、回车新行、退场与滚动一律采用临界阻尼（`ζ = 1.0` 或 `≥ 0.92`）**——任何贴近触发按钮的下拉窗只要存在可见反向过冲，在视觉上都会显得生硬甚至被误判为卡顿。

| 常量名 | 参数 (`response` / `damping` 或 `BaseSpring`) | 阻尼特性 | 适用场景 |
| :--- | :--- | :--- | :--- |
| `SPRING_MENU` | `0.19s, ζ = 1.0` | 严格临界阻尼（绝对零回弹） | 全部锚定下拉/右键/子菜单（高亮块类型、代码语言选择、顶栏 `…` 更多菜单、表格行列弹窗、左侧块菜单、`/` 斜杠与围栏菜单、Emoji 选择/补全、白板箭头端点弹窗） |
| `SPRING_POPOVER` | `0.22s, ζ = 1.0` | 严格临界阻尼（绝对零回弹） | 命令面板 `Ctrl+P`、查找替换 `Ctrl+F`、主页搜索条、缩放 HUD、脚注悬浮卡、浮动工具条、行内链接/图片条、Mermaid/Video/HTML 源码抽屉、`<details>`、主页卡片错峰、加载骨架 |
| `SPRING_VIEW` | `0.24s, ζ = 1.0` | 严格临界阻尼（零文字回弹） | 主页 ↔ 编辑区、设置子页、侧栏文件树 ↔ 大纲、文档标签内容切换、所见 ↔ 源码模式切换 |
| `SPRING_LEAVE` | `0.16s, ζ = 1.0` | 极速临界阻尼 | 一切浮层/抽屉/白板/灯箱的退场收起（内容不透明度提前淡出，退场期间放行鼠标事件） |
| `SPRING_LINE_ENTER` | `0.18s, ζ = 0.92` | 极快无过冲 | 编辑器回车新建行/拆块/软换行/表格增行时新块及下方块平滑落位 |
| `SPRING_PANEL` | `0.28s, ζ = 0.92` | 高阻尼顺滑 | 侧边栏开合、右侧快捷键抽屉、格式工具栏开合（推动正文但不晃眼） |
| `SPRING_SCROLL` | `0.34s, ζ = 1.0` | 严格临界阻尼 | 大纲跳转平滑滚动（绝不回弹防阅读晕眩） |
| `SPRING_FULLSCREEN` | `0.46s, ζ = 0.92` | 舒缓高阻尼（~460–540ms） | 图片灯箱编辑区 ↔ 系统全屏窗口级形变（配合 OS 全屏状态锁存） |
| `SPRING_ENTER` | `0.28s, ζ = 0.72` | 柔和微弹性（~3.8% 轻弹） | 图片灯箱展开与缩放还原、拖拽越界回弹、白板编辑层弹起、PPT 切页与进度条 |
| `SPRING_DRAG` / `SPRING_LIFT` | `0.3066s, ζ = 0.671` / `0.2755s, ζ = 0.526` | 轻微回弹 | 块拖拽、`Alt+↑/↓` 交换和缩进时的滑移 / 被拖起的块浮成卡片 |
| `SPRING_SLOT_FADE` / `SPRING_GLOW` | `0.2755s` / `1.34s`，`ζ = 1.0` | 严格临界阻尼 | 拖拽落点空位的渐显渐隐 / 落下后灰色慢慢褪掉 |
| `SPRING_MICRO_POP` | `0.22s, ζ = 0.62` | 轻微回弹 | 勾选任务时的对勾 |
| `SPRING_MORPH` | `0.34s, ζ = 0.86` | 舒展极微弹性 | 主页列表和宫格切换、卡片换位 |
| `CONTROL_SPRING` | `200ms, ζ = 0.64` | 灵动果冻感 | 同步注入 `Theme::motion.spring_control`（Switch / Checkbox 等控件） |
| `MOVE_SPRING` | `250ms, ζ = 0.64, ε = 0.1` | 灵动果冻感 | 同步注入 `Theme::motion.spring_move`（分段 TabBar 滑块） |
| `LENS_SPRING` | `250ms, ζ = 0.64, ε = 0.15` | 灵动果冻感 | 主页与设置左侧导航胶囊、页宽三卡选择框、大纲 Scroll-Spy 竖条、PPT 底部工具栏胶囊 |
| `SUBMENU_MORPH_SPRING` | `235ms, ζ = 0.66, ε = 0.2` | 柔润微弹 | 顶栏 `…` 更多菜单在不同二级子菜单行间切换时的纵向平滑随行 |
| `REVEAL_OPEN_SPRING` / `CLOSE` | `230ms ζ = 0.98` / `155ms ζ = 1.0` | 近临界 / 临界阻尼 | `MotionReveal` 折叠展开（如 `Ctrl+F` 替换行展开/收起） |
| 白板 `SETTLE` / `SNAPPY` | `SpringConfig(420, 41, 1)` / `(520, 46, 1)` | 临界阻尼 `ζ ≈ 1.0` | 白板查找栏、查找结果列表、导出图片弹窗、评论侧滑面板（`src/whiteboard/session/find_ui.rs`） |

`Theme::motion` 同步配置（`src/ui/theme.rs`）：
- `duration_fast = 120ms`（即 `motion::FADE_FAST`，`motion::fade_in` 也用它）、`duration_normal = 180ms`、`duration_slow = 260ms`
- `distance_short = rems(0.625)`（10px，驱动 `DialogEntrance::FadeSlide` 居中短距落位）

---

## 3. 全仓改造落点清单

### 3.1 底层动效引擎与主题令牌
- `src/ui/motion.rs`：重构 `MotionOffset`、`SpringSlide`（首帧布局后落戳 + `dt ≤ 1/30s` 限幅）、`OnceLock` O(1) `cached_settle_secs`、`OverlayPresence` / `overlay_presence_with`、`animate_menu_dir`、`animate_popover_dir`、`animate_view_dir`、`stagger_enter`、`reveal_vertical`、`shake_offset_px`、`rubber_band` 及完整单元测试。
- `src/ui/theme.rs`：将 `CONTROL_SPRING` / `MOVE_SPRING` 与 `duration_*` / `distance_short` 注入 `gpui-kit` 全局 `Theme::motion`。

### 3.2 Traveling Lens 滑动指示器
- **主页 & 设置页左侧导航栏**：`src/workspace/home_view/nav_rail.rs`（纵轴胶囊滑块）。
- **多文档顶栏标签蓝条**：`src/workspace/tabs/bar_view.rs`（重构为 `canvas` paint 阶段直接绘制 GPU 圆角矩形 + `LensAxis` 帧步长限幅弹簧 + 实时读取 `tab_scroll.offset().x`，彻底消除大文件切换跳帧与横滚脱节）。
- **侧栏大纲 Scroll-Spy 活跃竖条**：`src/workspace/chrome/sidebar_view.rs`（纵轴位置与透明度平滑随动）。
- **页宽三档卡片选择器**：`src/workspace/chrome/more_menu.rs`（横轴卡片高亮框滑行）。
- **PPT 底部工具栏（指针/画笔/激光笔/橡皮擦）**：`src/workspace/present/mod.rs`（横轴胶囊滑块）。

### 3.3 全站菜单、浮层、对话框与微交互
- **全部对话框改用 `DialogEntrance::FadeSlide`**：覆盖 `src/workspace/chrome/dialogs.rs`（退出/关闭保存确认、表格、链接、脚注、网络图片）、`src/workspace/ops/tree_ops.rs`（新建文件/文件夹、重命名）、`src/whiteboard/session/mod.rs`（白板放弃确认），并把表单校验轻颤改用亚像素 `motion::offset`。
- **顶栏 `…` 更多菜单重构防抖**：`src/workspace/chrome/more_menu.rs` 改为固定双子槽位 `h_flex().items_stretch()`（主菜单恒占索引 1 且按 `open_epoch` 仅播放一次入场），二级子面板在左侧固定槽位内绝对定位并经单次亚像素 `motion::offset(sub_dx, anim_top, ...)` 滑移，彻底杜绝 `Positioner` 引发的 120Hz 悬停抖动。
- **全部锚定下拉窗统一零回弹 `SPRING_MENU`**：覆盖 `chrome/menu.rs`（主菜单及二级子菜单，含高亮块类型、设置页 7 个下拉框、文件树与标签右键、工作区切换等）、`editor_view/block_controls.rs`（代码块语言选择）、`overlays/floating_bars.rs`（表格尺寸选择）、`overlays/block_menu.rs`、`overlays/slash_menu.rs`、`overlays/emoji_picker.rs`、`overlays/emoji_autocomplete.rs`、`whiteboard/session/ui.rs`（箭头端点样式窗）。
- **浮层 Presence 双速退场**：覆盖 `chrome/command_palette.rs`、`chrome/find_panel.rs`（含 `reveal_vertical` 替换行）、`chrome/menu.rs`、`chrome/more_menu.rs`、`home_view/mod.rs`（主页搜索条）、`ops/scroll.rs`（缩放 HUD）、`present/mod.rs`（操作/滚动提示），退场期间自动放行鼠标事件不遮挡编辑。
- **编辑器内部交互动效**：
  - 回车新行展开：`src/workspace/editing/navigation.rs` + `src/workspace/editor_view/mod.rs` + `src/workspace/mod.rs` + `src/workspace/ops/scroll.rs`（`EnterLineAnim` 驱动新块与下方块及光标同步滑落，连续回车叠加限幅 36px，虚拟化测高与视口底部滚动自动扣除偏移）。
  - 行内链接操作条、图片属性工具条、代码块主动折叠/展开（不误触滚动）：`src/workspace/editor_view/block_controls.rs`。
  - Mermaid / 视频源码编辑抽屉、HTML 分栏预览与 `<details>` 展开：`src/workspace/editor_view/media_cards.rs`、`src/workspace/editor_view/html_card.rs`。
  - 专注/放映悬浮顶栏 6px 亚像素下滑浮现（保持顶部固定悬停热区）：`src/workspace/chrome/top_bar.rs`、`src/workspace/chrome/immersive.rs`。
  - 格式栏亚像素跟移、所见 ↔ 源码切换与标签切换方向感知过渡：`src/workspace/mod.rs`、`src/workspace/editing/mod.rs`、`src/workspace/tabs/mod.rs`。
  - 侧边栏拖拽越界橡皮筋阻尼：`src/workspace/mod.rs`；块拖拽物理协同：`src/workspace/ops/block_drag.rs`。

### 3.4 图片灯箱、PPT 演示与白板
- **图片灯箱**（`src/workspace/overlays/image_lightbox.rs` + `src/workspace/mod.rs`）：
  - 同帧锁步渲染：工作区每帧同步 `stage_size_override`，`canvas` 绘制闭包按本帧实时 `stage.size` 居中与计算 Fit；
  - 全屏平滑：`SPRING_FULLSCREEN (0.46s, ζ=0.92)` + `full_pending` 等待 OS 全屏翻转（上限 90ms）后再起跳弹簧，容器严格夹紧 `[0, 1]`；
  - 缩放/还原弹簧与橡皮筋平移：新增 `anim_zoom` / `anim_pan_x` / `anim_pan_y`，滚轮/`+`/`-`/双击/`1:1`/还原全走平滑弹簧，拖拽越界橡皮筋回弹，触控板双指捏合与平移保持 1:1 实时跟手；
  - 完全展开后跳过背后正文与侧栏渲染，把完整帧率留给看图交互。
- **PPT 演示模式**（`src/workspace/present/mod.rs`）：切页改用 `SPRING_ENTER` + 亚像素 `motion::offset`（零重排）+ 前段快爬升不透明度曲线、进度条弹簧升级、页码随翻页方向弹性切换、底部工具栏 Traveling Lens 与提示淡入淡出。
- **白板**（`src/whiteboard/session/{find_ui.rs, ui.rs, mod.rs}` + `src/workspace/ops/whiteboard_ops.rs`）：面板弹簧切至临界阻尼、新增箭头端点弹窗动效、远程/无缓存白板增加 0ms 即时加载过渡层并原地交叉淡入真实画布。

### 3.5 异步冷启动过渡（消除等待硬切）
- **大文档冷启动过渡**：`src/workspace/ops/file_ops.rs` + `src/workspace/mod.rs` + `src/workspace/state.rs` + `src/workspace/tabs/mod.rs` 新增 `PendingDocOpen`：主页点击 0ms 立即滑入编辑页，65ms 内读完不闪骨架，超 65ms 柔和淡入骨架屏，后台解析完成再方向过渡淡入正文，切回主页/换标签自动按 `seq` 丢弃过期任务。
- **图床白板首次编辑过渡**：`src/workspace/ops/whiteboard_ops.rs` + `src/workspace/editing/keymap.rs` 新增 `LoadingWhiteboard`：未命中本地场景缓存时 0ms 弹出同尺寸加载层（支持 `Esc` / 取消按钮 / 切标签随时取消），下载与首帧光栅化完成后与真实白板原地交叉淡入，消除干等与二次弹跳。
- 新增双语词条 `doc_opening`、`wb_loading`（`locales/zh_CN.json`、`locales/en_US.json`）。

---

## 4. 关键工程踩坑与 GPUI 动效守则（留痕速查）

后续在 Plume 中新增任何交互动效，建议严格遵守以下 8 条在本次实测中验证过的原则：

1. **绝不用 `.mt()` / `.ml()` / `.top()` / `.left()` 驱动常规浮层或列表错峰动画**
   - 修改 Taffy 布局属性会每帧触发整棵子树的 Flexbox 重排，且 Taffy 会将边距取整到整数像素，导致弹簧末段出现肉眼可见的 `1px` 阶梯跳动；
   - 统一改用 `motion::offset` / `motion::animate_menu_dir` / `motion::animate_popover_dir` / `motion::animate_view_dir`（底层走 `window.with_element_offset`，亚像素 GPU 平移、零重排、hitbox 自动随动）。
2. **绝不在 `render()` 每帧路径上执行循环数值求解**
   - `spring_curve()` 的停稳时长计算已通过 `OnceLock` 缓存到 `cached_settle_secs`，新增弹簧常量务必同步加入缓存分支与单测。
3. **重型浮层与大文档切换必须做单帧 `dt` 限幅 + 首帧布局后落戳**
   - 首次展开含几十个 SVG 图标的下拉窗（如代码语言选择）或切换到大文档时，首帧渲染耗时可能达 40–120ms；纯壁钟计时会直接跳过前半段动画显得卡顿；
   - `SpringSlide` 与 `TabLensMetrics` 均采用 `dt ≤ 1/30s` 限幅（`SpringSlide` 首帧在 `child.request_layout` 后落戳），保证动画永远完整顺滑播完。
4. **锚定下拉窗与文字页面切忌欠阻尼过冲**
   - 下拉菜单紧贴触发按钮，哪怕 1.5% 的反向过冲在高 DPI 下也会表现成“弹出后往回抽一下”；菜单/浮层/视图切换必须保持 `ζ = 1.0`。
5. **在 `Popover`（`Anchor::TopRight`）内做动态二级面板时，禁止改变主菜单子节点索引或撑变 Popover 宽高**
   - 否则会触发 GPUI 重挂载主菜单重播入场动画，并让 `Positioner` 反复顶推主菜单形成 60–120Hz `on_hover` 死循环抖动；必须使用固定槽位 + 绝对定位 + `motion::offset`。
6. **全屏形变类覆盖层必须用本帧实时 `stage.size` 绘制并锁存 OS 全屏切换**
   - 绝不在 `render()` 里用上一帧缓存的 `self.stage.get()` 算好图片坐标再传给本帧 `canvas` 画，否则外框与内容必出现 1 帧滞后撕裂；且 OS `toggle_fullscreen()` 需等待窗口状态切换完成（带超时兜底）后再起跳弹簧。
7. **完全遮挡编辑区的全屏/大浮层（白板、图片灯箱、PPT）到位后务必跳过背后正文树渲染**
   - 保留同尺寸占位与 `measure_bounds` 节点即可，把全部帧预算留给前景交互与动画。
8. **编辑器正文块内的临时偏移（如 `EnterLineAnim`）必须同步接入 `measure_metas` 与 `ensure_caret_visible`**
   - 只要偏移汇入 `editor_view/mod.rs` 的 `shift_dy`，`on_children_prepainted` 会自动扣除 `dy` 避免虚拟化块高漂移；同时在 `ensure_caret_visible` 扣除 `enter_dy` 可确保视口底部回车首帧即滚到精确终位。

---

## 5. 验证记录

- `cargo check --bin Plume`：0 errors, 0 warnings
- `cargo test`：**576 passed, 0 failed**（含 `motion::tests` 全套物理曲线与零过冲断言、中英双语键一致性测试）
- `cargo clippy --all-targets`：本次改动全部 44 个文件 0 warnings
- `git diff --check` 与全改动文件 CRLF 换行检查全部通过

---

## 6. 后续更正（2026-12-22）

正文写的是重构当时的情况，下面几处已经不同，以这里和 `src/ui/motion.rs` 为准：

- **表单校验轻颤**不是原样移植：Plume 是 220ms、最大 ±5px，`liquid-glass` 的 `INPUT_SHAKE` 是 200ms、±2px。
- **主页**：卡片不再依次入场，浮动搜索条也已删除，切换页面只有一次整页滑入。`stagger_enter` 仍用于白板查找结果和 Agent 面板。
- **标签栏指示条**改用公共的 `LENS` 参数，按公式求解，仍保留单帧 `dt ≤ 1/30s` 的限制。
- **块拖拽**不再有自己的弹簧实现，改用 `motion::FrameSpring`。
- **勾选任务的对勾**原来每帧改边距和尺寸，违反守则第 1 条，已改成只变换画出来的图标。
- **页面切换**中途再次切换时，动画接着走完，不从头播。
- **减少动画**：除了跟随系统，设置里也可以单独选；切回窗口时会重新读取系统开关。
