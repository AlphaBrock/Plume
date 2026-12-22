# 白板（feat/whiteboard）修复实施方案

> 依据：对 `feat/whiteboard` 分支白板集成代码的 review。基线：`cargo clippy` 编译通过（约 30 条风格告警），`cargo test` 515 项全部通过，中英文 i18n 键齐全。
> 内核部分（`interaction/editor.rs`、`render/canvas.rs`、`core/*`）只抽查过关键位置，本方案不涉及对它们的重构。

## 已确定的决策

| 决策点 | 结论 |
| :--- | :--- |
| 新建白板后什么都没画就关闭 | **什么都不插入** |
| 会话右上角 X 按钮 | **改为「放弃修改」**：有改动时先弹确认，确认后丢弃；没改动时直接关闭 |
| 编辑浮层覆盖范围 | **只盖编辑区**，按 `editor_area_bounds` 定位，和图片查看器一致；顶栏和窗口控制按钮保持可用 |
| 手写字体下载源 | **只用 GitHub Release**（固定版本 + SHA-256 校验）；下载失败时引导用户「导入本地字体」 |

## 总体顺序

先保证数据不丢 → 再修功能 → 然后做性能 → 最后对齐样式。共 4 个阶段，每个阶段单独提交一次。每个阶段结束都要：

- 跑完整的 `cargo test` 和 `cargo clippy --all-targets`，不新增告警；
- 在本机实际运行，把该阶段的关键交互走一遍。

---

## 阶段 1：数据安全

### 1.1 写回目标改成稳定 ID，不再用位置

在 `src/workspace/ops/whiteboard_ops.rs` 新增枚举，替代现在闭包里捕获的 `insert_idx` / `img_addr` / `img_piece_idx`：

```rust
enum WhiteboardTarget {
    NewAfter { tab_id: u64, after_block_id: Option<u64> },
    Block    { tab_id: u64, block_id: u64 },
    Image    { tab_id: u64, block_id: u64, url: String }, // 按原 URL 找图，不用序号
}
```

所有写回统一走 `apply_whiteboard_result(target, result)`：

1. 按 `tab_id` 找文档：是当前标签就写 `self.doc`，否则写那个标签存着的文档（`tab_doc` 一类的访问方法）。
2. 按 `block_id` 或「块 ID + 原 URL」定位。
3. 目标块不存在时，把内容插到该文档末尾，并提示「原位置已不存在，已插入到文末」。**绝不静默丢弃。**

PicGo 上传完成的三处异步回调（`upload_whiteboard_block_to_picgo`、`commit_new_whiteboard_via_picgo`、`upload_and_update_image_svg`）全部改用这套逻辑，确保上传期间切换标签也不会写错文档、改错图片。

### 1.2 统一的同步收尾入口

- `WhiteboardSession` 新增 `take_outcome() -> Option<(FinishCallback, SessionOutcome)>`，同步取出回调和结果。
- `close_whiteboard_editor_if_open` 改为：取出后立即执行回调，**真正把修改写回**；然后释放会话和 GPU 纹理。
- 在以下离开路径的开头都调用它：
  - 切标签：`switch_tab_with_focus`（已有调用，改为写回语义）
  - 关标签：`close_tab` / `remove_tab`
  - 打开文件：`open_file_from_path`（包括从资源管理器通过单实例管道外部打开）
  - 切换源码模式：`set_mode`
  - 打开设置 / 回主页：`open_settings_page` 及回主页路径
  - 从磁盘重载文档
  - 关窗：放在 `confirm_close` 开头。白板内容先写进文档、文档变脏，现有的「是否保存」提示就能接住。
- 「放弃修改」不走这个入口，见 4.3。

### 1.3 浮层拦截鼠标

- `WhiteboardSession` 根节点加 `.occlude()`（对照 `image_lightbox.rs` 的做法）。
- 画布 `mouse_down` 里加 `cx.stop_propagation()`，避免点击穿透到侧栏、标签页和正文。

### 1.4 白板块不再算可编辑文本

- 新增 `RichBlock::is_card_block()`，即 `is_mermaid() || is_whiteboard()`。
- 以下原本只排除 Mermaid 的位置统一换成 `is_card_block()`：
  - `src/markdown/richtext/leaf_edit.rs`：`ordered_leaves`、`leaf_order_key`、跨块选区收集三处
  - `src/workspace/editor_view/block_controls.rs`：`wrap_code_and_raw_card` 的代码块外壳判断、`code_line_numbers_overlay` 的行号
  - `src/workspace/editor_view/mod.rs`：折叠代码块判断
- 插入白板后，光标放到白板块之后的段落；后面没有段落就补一个空段落。

### 1.5 打开时不丢数据

- **无法识别的元素原样保留**：`codec/file.rs` 解析时，把不认识的元素及其引用的 `files` 条目原样存入 `Loaded.passthrough: Vec<Value>`，同时保留原始 `appState`。`save` / `save_compact` 时再原样写回。
- **解析失败时不打开编辑器**：代码块非空但 `file::load` 失败，就拒绝进入编辑器，提示「白板数据无法解析」，不覆盖原内容。
- `update_code_block_by_id` 返回 `false` 时，走 1.1 的文末兜底。

### 1.6 修改判定改为保存结果的哈希

- 初始指纹在 `editor.restore()` **之后**计算。
- 指纹改为 `save_compact` 输出字符串的哈希，替代 `elements_fingerprint`（原实现不含 `frame`、`start_bind`、`end_bind`）。只在打开和关闭时各算一次。
- 效果：打开后不做任何修改直接关闭，不会把文档标脏，也不会触发重新上传；只改了画框归属或连线绑定也能正确保存。

### 1.7 `.excalidraw.svg` 改用官方格式，识别看内容

- **写入**改成官方格式：`<metadata>` 内依次写入 `<!-- payload-type:application/vnd.excalidraw+json -->`、`<!-- payload-version:2 -->`、`<!-- payload-start -->`。载荷是 Latin-1 的 base64，内容为 `{"version":"2","encoding":"bstring","compressed":true,"encoded":…}`。再加上 `<!-- svg-source:excalidraw -->`。
- **读取**同时兼容官方格式和现有的 `plume-excalidraw-v1:` 旧格式；外层 base64 解码后按 Latin-1 转成字符串，不再用 `String::from_utf8`。
- **识别**：`image_cache` 解码 SVG 时用 `has_embedded_scene` 检测并记一个标记。图片工具条的「编辑白板」入口看这个标记显示，不再只看 `.excalidraw.svg` 后缀，PicGo 改了文件名也不影响编辑。

### 阶段 1 单测

- `file`：未知元素 passthrough 往返；`appState` 保留
- `svg_embed`：按浏览器 `btoa` 的方式构造 Latin-1 编码的官方载荷，并能解码；旧 `plume-excalidraw-v1:` 载荷仍可读
- 会话：打开后不做修改直接关闭，判定为「未修改」
- `RichDoc`：白板块不出现在 `ordered_leaves` 中
- 写回：目标块被删除后走文末兜底；目标在非当前标签时写入该标签文档

### 阶段 1 手动验收

- 白板编辑中切标签、关标签、外部双击打开 .md、关窗：修改都被写回，关窗时出现「是否保存」提示
- 点击画布不会触发下层侧栏或正文
- 插入白板后直接打字，不会改动白板 JSON

---

## 阶段 2：功能 bug

| 问题 | 修法 | 涉及位置 |
| :--- | :--- | :--- |
| 卡片外面多包一层代码块外壳 | 1.4 已处理；块菜单图标给白板配一个专用图标 | `block_chrome.rs` |
| 新建后没画就关闭仍插入空块 | 什么都不插入（已定决策） | `whiteboard_ops.rs::insert_whiteboard` |
| 字体下载地址 404 | 改为 `https://github.com/lxgw/kose-font/releases/download/v3.126/Xiaolai-Regular.ttf`；加 `HAND_FONT_SHA256` 常量（实施时下载一次算出），校验失败拒绝安装；删除 jsDelivr 镜像 | `whiteboard/platform.rs` |
| 字体下载失败无引导 | 失败时在设置项描述里给出「下载失败，可点击『导入本地字体』」，并让导入按钮更醒目 | `settings_view/mod.rs` |
| 空白板导出成原始 JSON | HTML / DOCX 导出：解析成功但元素为空时，什么都不输出（仍然吞掉该代码块） | `export/html.rs`、`export/docx/builder.rs` |
| PicGo 新建产生两条撤销记录 | 新增 `RichDoc::insert_image_paragraph`，一步插入图片段落 | `block_ops.rs`、`whiteboard_ops.rs` |
| 远程白板回落为内联块时旧图还留着 | 图片所在段落只有这一张图时，整块替换成内联白板块；段落里还有别的内容时，插到它后面，并使用新的专用提示文案（不再借用设置页说明） | `whiteboard_ops.rs`、locales |
| 「前往设置」跳过正常流程 | 改为 `open_settings_page(Some(SettingsPage::Editor), …)` | `whiteboard_ops.rs` |
| 帧缓存键不完整 | 把查找查询字符串、具体悬停的手柄（类型 + 序号）也算进帧哈希 | `session/mod.rs::frame` |
| 硬编码的中文/英文错误信息 | 新增 `WbError` 枚举，每个变体对应一个 locale 键，在 UI 层统一翻译；卡片错误前缀走 locale | `whiteboard_ops.rs`、`whiteboard_engine.rs`、`session/input.rs`、`platform.rs`、`whiteboard_card.rs` |
| `draw` / `sketch` 别名与渲染判定不一致 | 从 `lang.rs` 的 excalidraw 别名中去掉 `draw`、`sketch` | `markdown/lang.rs` |

### 阶段 2 单测

- 空白板在 HTML / DOCX 导出中不产生任何输出
- 字体 SHA-256 不匹配时 `install_hand_font_from_bytes` 返回错误
- PicGo 成功插入后，`RichDoc` 撤销一步即回到插入前

---

## 阶段 3：性能

### 3.1 编辑态改成双层合成

- **底图层**：不活动的元素画进底图层的 `RenderImage`，只有它们变化或镜头移动时才重画并重新上传。
- **活动层**：正在拖动的元素、选框、手柄、光标、查找高亮、激光笔画进一个透明小图。尺寸只取这些内容的外包框（脏矩形），每帧只重画并上传这一小块。
- 绘制时调用两次 `paint_image` 叠加。
- 删除现有的 `scratch` 假复用逻辑及其错误注释；每次替换图层时，旧纹理仍然交给 `image_cache::queue_drop_image`。

### 3.2 白板打开时跳过正文渲染

`whiteboard_editor.is_some()` 时，`editor_column` 只渲染一个同尺寸的空占位，保留滚动位置与测量节点（`measure_bounds`）。会话关闭后恢复正常渲染。

### 3.3 阅读态卡片去掉每帧全量计算

- 在工作区里用 `(block_id, doc.revision)` 缓存 `src_key`，只有文档改动后才重新哈希。
- 卡片不再每帧 `code.to_string()`；复制按钮只传 `block_id`，点击时再去取内容。
- 贴图压缩：`picture::from_bytes` 把位图长边限制在 1600 px 以内重新编码（有透明通道保留 PNG），并按内容哈希去重。

### 3.4 其他

- 复制图片（卡片和会话内）改到后台线程执行，完成后再写剪贴板。
- 「手写字体是否已安装」改用原子变量缓存，安装、移除、导入时刷新，不再每帧 stat 文件系统。
- 字体下载支持取消：传入 `AtomicBool`，在进度回调中检查；`.part` 临时文件在取消或失败时清理。
- 深色模式下，带内嵌场景数据的 SVG 光栅化后做 Excalidraw 风格反色（反相约 93% + 色相旋转 180°）。
- `render/glyphs.rs`：用于 4.3 属性面板的图标，否则删除；去掉 `whiteboard/mod.rs` 的 `#![allow(dead_code)]`，清理真正没用到的代码。
- `whiteboard_engine.rs`：`remove_entry` 时同时从 `order` 中移除，避免残留键提前挤占 LRU 名额。

### 阶段 3 验收

- 用含 10+ 个白板块的大文档快速滚动，无明显卡顿
- 白板内连续拖动绘制，帧率稳定；任务管理器中内存无持续上涨
- 用隔离实例测内存的方法，开关白板编辑器 10 次，工作集与显存回落到编辑前 ±2 MB 以内
- 静止待机 CPU 为 0%

---

## 阶段 4：UI 对齐

### 4.1 浮层只盖编辑区

- 按 `editor_area_bounds` 定位（参考 `render_image_viewer` 的定位方式），顶栏、标签页和窗口控制按钮保持可用。
- 用户点击顶栏标签页时，由 1.2 的收尾逻辑先写回再切换。

### 4.2 卡片复用 Mermaid 的卡片骨架

- 从 `render_mermaid_card` 抽出公共函数 `diagram_card_shell`，统一：`CODE_RADIUS` 圆角、`pal.code_bg` 背景、`pal.code_border` 边框、高 36 的 `pal.code_header_bg` 标题栏、悬停边框、单击 `stop_propagation`。
- 品牌图标改用 `lang::lookup("excalidraw")` + `render_lang_icon`（已有 `assets/icons/langs/excalidraw.svg`）。
- 右侧操作全部做成纯图标 + tooltip：复制图片（`image.svg`）、复制源码（`copy.svg`）、上传至图床（`cloud-upload.svg`，仅开启 PicGo 时显示）、编辑（`pen-tool.svg`）。
- 加上「重新渲染时沿用上一张图」，以及按实际宽度测量（和 `mermaid_avail_w` 相同的机制）。
- 修正可用宽度很小时的宽高比变形；去掉深色背景硬编码 `0x16171a`。

### 4.3 会话界面

- **配色**：画布选区强调色改用 `pal.accent`，画布背景改用调色板颜色，不再硬编码 `0x006cca`、`0x121212`。
- **层级**：导出菜单放到属性面板之后渲染，不再被面板盖住。
- **属性面板**：改为可滚动（`overflow_y_scroll`）；线型、边角、箭头类型等控件用图标（`glyphs.rs` 或 Lucide）代替 Unicode 字符。
- **tooltip**：「更多」「查找」「关闭」和缩放按钮都补上，工具 tooltip 带快捷键；「置底」「置顶」拆成两个文案键（`wb_send_to_back` / `wb_bring_to_front`）。
- **X 按钮 → 放弃修改**（已定决策）：
  - tooltip 为「放弃修改」；
  - 有改动时弹确认对话框，确认后丢弃改动并关闭，回调结果视为「未修改」；
  - 没有改动时直接关闭；
  - 「完成」按钮和 Esc 仍然是保存并关闭。

### 4.4 其他

- 图片工具条中的编辑入口改为 `tool_icon_btn(pen-tool)`，和其他按钮一致。
- 设置页：去掉「主程序零额外体积」「zero binary bloat」这类实现层面的说法；「存储策略」并进分组说明，不再单独占一行空控件。

### 阶段 4 手动验收

- 深色、浅色、毛玻璃三种主题下，卡片与 Mermaid 卡片视觉一致
- 窄窗口（约 900 px 宽）下，顶部工具栏不重叠，属性面板可完整滚动
- X 放弃修改：有改动时出现确认，确认后文档不变；没改动时直接关闭

---

## 新增 / 调整的 i18n 键（中英文同步）

- `wb_target_missing`：原位置已不存在，已插入到文末
- `wb_parse_failed`：白板数据无法解析
- `wb_remote_saved_inline`：远程白板已改为内联保存
- `wb_discard`、`wb_discard_confirm`：放弃修改及确认文案
- `wb_send_to_back`、`wb_bring_to_front`
- `settings_wb_hand_font_download_failed`：下载失败，可导入本地字体
- `WbError` 各变体对应的错误文案

## 风险与注意事项

- 1.7 改写入格式后，已有的 `plume-excalidraw-v1:` 文件仍可读取；下次保存时会自动升级为官方格式。
- 3.1 双层合成会改动会话渲染主路径，需要重点手测：拖动、旋转、多选、文字编辑光标、激光笔、查找高亮。
- 3.2 跳过正文渲染时，要确保关闭会话后滚动位置、光标和浮动工具条状态都能恢复。
