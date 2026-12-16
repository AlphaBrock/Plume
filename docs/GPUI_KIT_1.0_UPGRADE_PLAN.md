# gpui-kit 0.12 → 1.0 升级实施方案

> 基线：Plume v0.5.2（`gpui-kit =0.12.0`，后端 `gpui-pre 0.3.15`，Windows 平台层为 vendor 补丁版 `gpui-pre-windows 0.3.15`）
>
> 目标：`gpui-kit ~1.0`（后端官方 `gpui =0.3.0`，Windows 平台层 `gpui_platform_windows` + `gpui_renderer_d3d11` `=0.3.0`），**保留 Plume 现有全部 Windows 平台补丁的行为**。
>
> 状态：方案阶段，尚未动代码。

---

## 1. 为什么不是改个版本号就行

1. **后端换了。** 1.0 默认后端从 Kit 维护的 `gpui-pre` 快照换成 Zed 官方独立发布的 `gpui 0.3.0`。`gpui_kit::*` 改为重导出官方类型。
2. **Windows 平台层拆成了两个 crate。** `gpui-pre-windows`（单 crate）→ `gpui_platform_windows`（窗口、事件、DirectWrite、vsync、Direct Manipulation）+ `gpui_renderer_d3d11`（`directx_atlas.rs` / `directx_devices.rs` / `directx_renderer.rs` / `shaders.hlsl`）。
3. **`[patch.crates-io] gpui-pre-windows` 会静默失效。** 官方后端根本不依赖 `gpui-pre-windows`，补丁不再生效，Cargo 只给一条 "patch was not used" 警告；而 `src/platform/windows.rs` 调用的 `gpui_windows::trim_window_gpu_memory` / `suspend_window_gpu_for_minimize` 是补丁新增的函数，会直接编译失败。
4. **0.13 也要求重做补丁。** 0.13 依赖 `gpui-pre 0.3.16`，其 Windows 层相对 0.3.15 改了约 1500 行，与补丁重叠的文件有 `window.rs`、`events.rs`、`platform.rs`、`direct_write.rs`、`util.rs`。先升 0.13 再升 1.0 等于重做两次，所以**直接升 1.0**。

好消息：官方 0.3.0 的 Windows 代码与 `gpui-pre-windows 0.3.15` 同源（都来自 Zed），只是拆了 crate、文件名基本一致；补丁依赖的核心钩子 `PlatformWindow::frame_waker` / `schedule_frame` 在 `gpui 0.3.0` 中仍然存在（`src/platform.rs:1355`、`:1418`）。补丁可以逐项平移，不需要重新设计。

## 2. 现有 Windows 补丁清单与迁移去向

补丁与上游 `gpui-pre-windows 0.3.15` 相比约 1000 行改动（忽略 CRLF），按功能拆成 9 项：

| # | 补丁 | 现所在文件 | 迁移到 | 官方 0.3.0 是否仍需要 |
|---|---|---|---|---|
| P1 | **Server 2016 字体**：`IDWriteFactory5` 降为 `IDWriteFactory4`，内存字体加载（需 1703+）改为可选，失败回退系统字体；`PLUME_GPUI_LEGACY_DWRITE` 测试开关 | `direct_write.rs`（+`directx_renderer.rs` 测试里一处） | `gpui_platform_windows/src/direct_write.rs` | 需要（官方仍硬要求 `IDWriteFactory5`） |
| P2 | **Server 2016 DXGI**：`IDXGIFactory6` 降为 `IDXGIFactory2` | `directx_devices.rs`、`directx_renderer.rs` | `gpui_renderer_d3d11` | 需要（官方仍用 `IDXGIFactory6`） |
| P3 | **去掉 `u_strlen`**（ICU，Server 2016 无 `icu.dll`），改为手动找 `\0` | `destination_list.rs` | `gpui_platform_windows` | 需要（官方仍调用 `u_strlen`） |
| P4 | **PopUp 窗口样式**：`WINDOW_STYLE(0x0)` → `WS_POPUP` | `window.rs` | `gpui_platform_windows` | 需要（官方 `window.rs:502` 未修） |
| P5 | **GPU 内存回收**：字形图集按阈值整页回收；≥512px 等大图走独占纹理、释放即 `Flush`；实例缓冲超 4 倍初始容量时收缩；深度缓冲按需重建；`trim_memory()` + `IDXGIDevice3::Trim()`；最小化时交换链缩到 1×1（`suspend_for_minimize`） | `directx_atlas.rs`、`directx_renderer.rs` | `gpui_renderer_d3d11`（实现）+ `gpui_platform_windows/src/window.rs`（对外函数） | 需要 |
| P6 | **按需出帧**：vsync 线程无帧需求时挂起（`FrameDemand` + `Condvar`），实现 `frame_waker` / `schedule_frame`，单窗口最短帧间隔 7.5ms，停顿后的首帧不等 vsync；高精度可等待计时器替代 `Sleep` | `vsync.rs`、`platform.rs`、`window.rs`、`events.rs` | `gpui_platform_windows` | 需要（官方 `platform.rs:477` 仍每个 vsync 无条件 invalidate） |
| P7 | **触控板惯性**：Direct Manipulation 手势/惯性进行中或接触后 300ms 内持续请求帧（配合 P6） | `direct_manipulation.rs`、`events.rs` | `gpui_platform_windows` | 需要（P6 的配套） |
| P8 | **UI 缩放度**：`effective_ui_scale`（跟随系统 / 智能高 DPI / 70–150%），`WM_GPUI_UI_SCALE_CHANGED`（`WM_USER + 12`）运行时切换，`PLUME_UI_SCALE_SPEC` 初始值 | `util.rs`、`events.rs`、`window.rs` | `gpui_platform_windows` | 需要（Plume 设置页依赖） |
| P9 | **最小化恢复**：`WM_SIZE` 识别从挂起状态恢复，强制 resize 交换链并重绘 | `events.rs`、`window.rs` | `gpui_platform_windows` | 需要（P5 的配套） |

另：`Cargo.toml` 多开了 `Win32_Graphics_Dxgi` feature（P5 用到 `IDXGIDevice3`），迁移时加到 `gpui_renderer_d3d11` 的 `windows` 依赖上。

**跨 crate 边界的唯一新工作**：P5 的 `trim_memory()` / `suspend_for_minimize()` 现在是 `pub(crate)`，拆 crate 后要在 `gpui_renderer_d3d11` 里改为 `pub`（`D3D11Renderer` 已是 `pub` 类型），`gpui_platform_windows` 通过 `graphics.rs` 里的 `GraphicsRenderer` 别名调用。`clear_glyph_atlases` 等保持 crate 内部。

## 3. Plume 侧代码改动

### 3.1 依赖（`Cargo.toml`）

```diff
-gpui-kit = { version = "=0.12.0" }
+gpui-kit = { version = "~1.0" }

 [target.'cfg(windows)'.dependencies]
-gpui-pre-windows = "0.3.15"
+# 直接依赖只为调用补丁导出的 trim_window_gpu_memory 等函数；版本必须与 gpui-kit 锁定的一致
+gpui_platform_windows = "=0.3.0"

 [patch.crates-io]
-gpui-pre-windows = { path = "vendor/gpui-pre-windows-0.3.15" }
+gpui_platform_windows = { path = "vendor/gpui_platform_windows-0.3.0" }
+gpui_renderer_d3d11 = { path = "vendor/gpui_renderer_d3d11-0.3.0" }
```

- 用 `~1.0` 而不是 `^1.0`：gpui-kit 只在 1.x 小版本升级 GPUI，而每次 GPUI 升级都要重新确认 vendor 补丁，所以只自动接受补丁版本。
- 升级后检查 `cargo tree -i gpui-pre`，确认 `gpui-pre*` 系列完全从依赖图里消失（不应同时存在两套 GPUI 运行时）。
- `vendor/gpui-pre-windows-0.3.15` 在新补丁验证通过后删除。

### 3.2 已确认需要改的代码

| 位置 | 改动 | 来源 |
|---|---|---|
| `src/platform/windows.rs:1198`、`:1213` | `gpui_windows::` → `gpui_platform_windows::` | 后端切换 |
| `src/workspace/mod.rs:159` | `gpui_kit::open_window` 改为返回 `Task`：把 `match result { Ok((handle, entity)) => … }` 整段（Root 样式、热交接恢复、单实例管道监听）移进 `cx.spawn(async move \|cx\| { let (handle, entity) = task.await?; … })`；构建闭包必须 `'static`（目前已是 `move`，需确认没有借用局部变量） | 0.13 #4409 |
| `open_dialog` / `open_alert_dialog` 共 7 处（`workspace/chrome/dialogs.rs`、`workspace/ops/tree_ops.rs`、`whiteboard/session/mod.rs`） | 返回值从 `()` 变为 `DialogId`；试编译确认现有写法均为语句，**无需改动** | 0.13 #4297 |
| `src/platform/windows.rs` 的 `WinHttpClient` | 实现的 `HttpClient` trait 换成官方 `gpui` 的版本；试编译确认签名兼容，**无需改动**，但需实测图片下载与更新检查 | 1.0 #4576 |

以下 breaking change 已核对 **不影响** Plume：`IconName` `#[non_exhaustive]`（Plume 的 `match icon` 匹配的是字符串/自有结构体）、`Colorize::mix` 权重（未使用）、`Sheet::title`（未使用）、`TextMark` / `BlockNode::Root` 新字段（只用 `TextMark::default()`，未构造 `Root`）、tree-sitter 0.27（未注册自定义语法）、`gpui-kit-assets` 的 `bundled` feature（经 `assets` feature 自动开启）。

### 3.3 试编译结果（2026-12-16）

在临时 worktree 中只把 `gpui-kit` 改为 `~1.0`、其余不动，执行 `cargo update -p gpui-kit && cargo check`：

```text
src\platform\windows.rs:1198:19: error[E0425]: cannot find function `trim_window_gpu_memory` in crate `gpui_windows`
src\platform\windows.rs:1213:19: error[E0425]: cannot find function `suspend_window_gpu_for_minimize` in crate `gpui_windows`
src\workspace\mod.rs:196:9: error[E0308]: mismatched types: expected `Task<Result<(_, Entity<_>), Error>>`, found `Result<_, _>`
src\workspace\mod.rs:255:9: error[E0308]: mismatched types: expected `Task<Result<(_, Entity<_>), Error>>`, found `Result<_, _>`
warning: patch `gpui-pre-windows v0.3.15 (...vendor/gpui-pre-windows-0.3.15)` was not used in the crate graph
```

结论：

- **Plume 侧只有 4 个类型错误**，对应 3.2 表中的前两行（补丁函数缺失、`open_window` 异步）。`open_dialog` 的 7 处调用与 `WinHttpClient` 均未报错，无需改动。修完这 4 处后可能还会暴露借用检查阶段的错误（rustc 在类型错误存在时不进入借用检查），预计很少。
- **确认了"两套 GPUI 运行时"风险**：`gpui-pre-windows = "0.3.15"` 是 caret 依赖，被解析成了 crates.io 上未打补丁的 `0.3.16`，它又带进了完整的 `gpui-pre 0.3.16` 与 `gpui-pre-d3d11 0.3.16`，与 gpui-kit 使用的官方 `gpui 0.3.0` 并存。只改版本号就能编译通过的话，会悄悄丢掉所有 Windows 补丁、多编译一整套 GPUI、并且 `gpui_windows::*` 调用操作的根本不是实际渲染窗口的那套运行时。3.1 节必须把直接依赖换成 `gpui_platform_windows =0.3.0`，不能保留 `gpui-pre-windows`。
- 解析出的后端版本：`gpui v0.3.0`、`gpui_platform_windows v0.3.0`、`gpui_renderer_d3d11 v0.3.0`、`gpui-kit v1.0.0`；同时 `wgpu` 30 → 31、`taffy` 0.15 → 0.16 随之升级。

### 3.4 只改行为、需要人工回归的点

- 输入框变只读/禁用时清空撤销历史（查找框、重命名框等）。
- 单行输入框粘贴多行时换行变空格（查找框、命令面板）。
- 焦点切换时滚动区域自动滚到焦点控件，无法关闭（设置页、文件树）。
- `TextView` 行内图片改为基线对齐（编辑器 `RenderContext` 内的行内图片、公式）。

## 4. 实施步骤

在新分支 `chore/gpui-kit-1.0` 上进行，每一步单独提交，便于二分定位与回滚。

| 阶段 | 内容 | 完成标志 |
|---|---|---|
| 0. 基线 | 在 main 上用现有基准（`docs/BENCHMARK.md` 的冷启动、内存、帧节奏）跑一份 v0.5.2 基线并存档 | 基线 JSON 入库 |
| 1. 引入原版官方 crate | 把 `gpui_platform_windows 0.3.0`、`gpui_renderer_d3d11 0.3.0` 原样解包到 `vendor/`（**先单独提交未改动的原版**，后续补丁 diff 才可审阅）；改 `Cargo.toml` 依赖与 `[patch]` | `cargo tree` 中只剩官方 GPUI；`[patch]` 无 "not used" 警告 |
| 2. 平移兼容性补丁 | P1、P2、P3、P4 | 编译通过；`PLUME_GPUI_LEGACY_DWRITE=1` 下可启动 |
| 3. 平移内存补丁 | P5、P9，`trim_memory` 等改为 `pub` 跨 crate 导出；保留原有单元测试（图集回收、独占纹理） | vendor crate 自身测试通过 |
| 4. 平移帧调度补丁 | P6、P7 | 空闲时 vsync 线程挂起；触控板惯性滚动不掉帧 |
| 5. 平移缩放补丁 | P8 | 设置页切换缩放即时生效，重启后保持 |
| 6. Plume 侧迁移 | 3.2 与 3.3 中全部改动 | `cargo check`、`cargo clippy --all-targets` 零警告，`cargo test` 全过 |
| 7. 验证 | 第 5 节清单 | 全部通过 |
| 8. 收尾 | 删除 `vendor/gpui-pre-windows-0.3.15`；更新 `THIRD_PARTY_NOTICES.txt`（新 crate 的许可证）、`docs/HOT_UPDATE_DESIGN.md` 中的版本基线、双语 CHANGELOG | PR 可合并 |

## 5. 验证清单

**自动**
- `cargo check` / `cargo clippy --all-targets` / `cargo test`（含 vendor crate 的测试）。
- `cargo tree -i gpui-pre` 无结果；`cargo tree -d` 中不出现两个版本的 `gpui`。

**Windows 11 真机**
- 冷启动、打开大文档、标签切换、所见即所得编辑、源码模式、白板、导出（HTML / DOCX / PDF）、Mermaid、公式。
- 空闲 CPU 与帧节奏：与阶段 0 基线对比（重点 `benchmark-results-*-frame-pacing.json` 的指标），按需出帧必须仍然生效：空闲窗口不应每个 vsync 收到 `WM_PAINT`。
- 120Hz 及以上显示器下滚动、动画、光标闪烁帧率不降。
- 触控板双指滚动与惯性。
- 最小化 → 恢复：显存/共享内存回落、恢复后画面完整无残影。
- 长时间编辑后图集回收：字形重新填充无闪烁、无缺字。
- UI 缩放：设置页逐档切换（跟随系统 / 智能 / 70%–150%），多显示器不同 DPI 间拖动窗口。
- PopUp 窗口（菜单、浮层）样式正确，无标题栏闪现。
- 热更新交接：用 v0.5.2 热更新到新版本，确认状态快照还原正常（交接协议是 Plume 自己的 serde 结构，理论不受影响，但新进程换了 GPUI 运行时，必须实测）。
- 3.4 节的行为变化逐项回归。

**Windows Server 2016 / 1607**
- 真机或虚拟机启动、编辑、字体显示（内存字体不可用时回退系统字体）。
- 没有条件时至少在 Windows 11 上用 `PLUME_GPUI_LEGACY_DWRITE=1` 走一遍旧路径。

## 6. 风险与回滚

| 风险 | 应对 |
|---|---|
| 官方 0.3.0 的 Windows 代码相对 0.3.15 改了约 1500 行，补丁上下文变化，平移时漏改或语义不一致 | 按 P1–P9 逐项平移、逐项提交；每项对照原补丁 diff 自查；内存与帧调度用基准数据验收，而不是只看能否编译 |
| 官方 GPUI 核心与 gpui-pre 行为差异（布局、文本、焦点） | 第 5 节真机全量回归；问题优先在 Plume 侧绕过，必要时再加补丁 |
| Server 2016 无测试环境 | 使用 `PLUME_GPUI_LEGACY_DWRITE` 开关覆盖字体路径；DXGI 1.2 / 无 ICU 路径需在发布说明中注明待验证 |
| 以后 gpui-kit 1.x 小版本升级 GPUI | `~1.0` 锁定；每次小版本升级重复第 1、2–5 阶段的平移，并更新本文档 |
| 升级失败需要回退 | 所有工作在独立分支，main 不受影响；合并后出问题可整体 revert 该 PR，`Cargo.lock` 一并回退 |

## 7. 工作量估计

| 部分 | 估计 |
|---|---|
| 阶段 1（引入原版 crate、依赖调整） | 0.5 天 |
| 阶段 2–5（P1–P9 平移） | 2–3 天（P5、P6 占大头） |
| 阶段 6（Plume 侧迁移，试编译仅 4 个错误） | 0.5 天 |
| 阶段 7（验证，含基准对比） | 1–2 天 |
| **合计** | **约 4–6 个工作日**，其中约七成在补丁平移与验证 |

## 8. 升级后可顺带做的改进（不在本次范围）

- 所见即所得模式渲染上标/下标：`TextMark` 新增的 `script` 字段（导出已支持 `<sup>`，编辑器还没画）。
- 查找面板加「全词匹配」：`SearchMatcher::set_whole_word`。
- 文件树按需加载子目录：`TreeItem::folder`。
- 源码模式保存/恢复多选区：`InputBaseState::selections` / `set_selections`。
- 用 `gpui_kit::driver`（仅 debug 构建）搭 UI 自动化回归测试。
