# gpui-kit 0.12 → 1.0 升级实施方案

> 基线：Plume v0.5.2（`gpui-kit =0.12.0`，后端 `gpui-pre 0.3.15`，Windows 平台层为 vendor 补丁版 `gpui-pre-windows 0.3.15`）
>
> 目标：`gpui-kit ~1.0`（后端官方 `gpui =0.3.0`，Windows 平台层 `gpui_platform_windows` + `gpui_renderer_d3d11` `=0.3.0`），**保留 Plume 现有全部 Windows 平台补丁的行为**。
>
> 状态：已在分支 `claude/gpui-kit-1-0-d90d92` 实施（2026-12-16），自动验证全部通过；真机回归项见第 5 节"待人工验证"。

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
| P10 | **（升级后新增）缺失字体不重扫系统字体**：找不到字体族时，只有收到 `WM_FONTCHANGE` 之后才带 `checkForUpdates` 重取系统字体集合，详见 3.3.2 | — | `gpui_platform_windows/src/direct_write.rs`、`events.rs` | 需要（gpui-component 1.0 启动时必然触发） |
| P11 | **（升级后新增）最小化时释放图片纹理**：`suspend_for_minimize` 把图集里的图片图块全部移除并 `Flush`，详见 3.3.3 | — | `gpui_renderer_d3d11/src/directx_atlas.rs`、`directx_renderer.rs` | 需要（GPUI 0.3.0 推迟了 `drop_image`） |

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

### 3.3.1 实施结果（2026-12-16）

在分支 `claude/gpui-kit-1-0-d90d92` 上按第 4 节分步提交（原版 crate → P1–P4 → P5+P9 → P6+P7 → P8 → Plume 侧迁移 → 删除旧补丁）。

- **补丁平移方式**：先用 `diff -r -u --strip-trailing-cr` 得出旧补丁相对原版 `gpui-pre-windows 0.3.15` 的精确改动，把文件路径映射到新的两个 crate 后逐组用 `patch` 套用，失败或有 fuzz 的块手工核对。旧补丁新增的 980 行中，除下列有意改写的地方外，全部原样出现在新 vendor 代码里。
- **与旧补丁不同、需要审阅的地方**：
  - **图集（P5）**：官方 0.3.0 自己加了独占纹理（任一边 > 512px，任何类型）、`is_image` 分页、`remove_where` 与"字形失效"标志（窗口级字形缓存据此清空）。新补丁保留官方逻辑，在其上叠加 Plume 的彩色图片阈值（≥512，或 ≥256×64），保留"从最旧页开始分配"和释放图片纹理即 `Flush`；`clear_glyph_atlases` 改用 `AtlasState::remove_where` 实现，不再自己维护 `non_polychrome_keys` 集合——这样移除字形会自动置位失效标志，官方新增的窗口字形缓存不会继续引用已删除的纹理。官方的"图块空间复用"测试用 500×500 图片，在 Plume 阈值下会走独占纹理，因此换成旧补丁的 240×240 版本；新增一个 400×300 走独占纹理的测试。
  - **渲染器（P5/P9）**：官方把 `resize` 拆成不返回错误的 `resize` 与内部的 `try_resize`，补丁里的 resize 调用改用 `try_resize`；`pre_draw` 的签名随字体参数变化手工合并。官方新增的"不透明四边形"深度预通道每帧都用深度缓冲，补丁的"空闲丢弃深度缓冲、下次绘制前重建"逻辑在 `pre_draw` 开头执行，早于该通道。`trim_memory` / `suspend_for_minimize` 改为 `pub`，平台层通过 `graphics.rs` 的 `GraphicsRenderer` 别名调用；未启用 `d3d11` feature 时的占位 `GraphicsRenderer` 也补了同名方法，保证 crate 在该配置下仍可编译。
  - **UI 缩放消息（P8）**：官方把自定义消息重新编号为 `WM_USER + 1..8`，`WM_GPUI_UI_SCALE_CHANGED` 保持 Plume 应用侧硬编码的 `WM_USER + 12`（不再跟随链式定义），与官方消息不冲突。
  - **字体参数（P1）**：`get_font_info` 的 `IDWriteFactory5` 在官方版本里移到了 `direct_write.rs` 的 `system_font_rendering_params`，同样降为 `IDWriteFactory4`。
  - **vsync 线程（P6）**：官方把 `scheduler::` 改名为 `gpui_scheduler::`，其余与旧补丁一致；GPUI 核心里调用 `frame_waker` / `schedule_frame` 的代码与 `gpui-pre 0.3.15` 逐行相同。
- **Plume 侧**：编译错误与试编译一致，只有 3.3 列出的 4 处；修完后没有再出现借用检查错误。`open_window` 之后的 Root 样式、热交接还原与单实例管道监听整段移入 `cx.spawn`，顺序不变。

### 3.3.2 启动变慢与工作集翻倍的排查（2026-12-16）

A/B 基准里的两项回退经排查结论如下：

- **工作集"翻倍"是统计假象，没有真实回退**。single-small 场景 main 的两次运行工作集分别是 127.6 MB 和 2.2 MB（后一次采样时进程工作集刚被系统修剪），两次取中位数得出 64.9 MB；新分支两次是 129.0 / 127.8 MB。另做两边各 6 次的交替启动（首帧后 1.5 秒采样），两边工作集都是 146–148 MB、私有内存都是 113 MB 左右，峰值工作集也一致。
- **启动慢约 85 ms，原因是 gpui-component 1.0 的等宽字体探测踩中了 DirectWrite 的系统字体重扫**：
  - 在启动路径上打点（`PLUME_BENCH_LOG` 里程碑）后，差距全部落在 `gpui_kit::init`：main 约 3 ms，新分支约 85 ms；窗口创建、首次布局、首帧绘制两边耗时相同。
  - gpui-component 1.0 的 `theme/mono_font.rs` 不再枚举全部字体，改为解析一个故意不存在的字体族 `gpui-kit-font-that-is-not-installed`，与候选字体比较解析结果来判断是否安装。
  - 官方 `direct_write.rs` 的 `select_and_cache_font` 对找不到的字体族一律调用 `GetSystemFontCollection(false, …, checkForUpdates = true)` 重取系统字体集合再查一遍，这一步要重新扫描字体目录。实测解析 Segoe UI / Consolas 各约 0.1 ms，解析不存在的字体族首次约 80 ms、之后每个新的不存在字体族约 12 ms。旧 `gpui-pre-windows 0.3.15` 也有同样的重扫逻辑，只是 gpui-component 0.12 启动时不会触发。
  - **修复（P10）**：系统字体集合是启动时新建的，本来就是最新的。改为只在 Windows 广播 `WM_FONTCHANGE`（安装或删除字体）之后，下一次找不到字体族时才重扫一次。修复后解析不存在字体族约 0.4 ms，`gpui_kit::init` 回到约 3 ms。两边各 6 次交替启动的中位数：窗口出现 main 145 ms / 新分支 146 ms，首帧 317 ms / 305 ms，已与 main 持平。
  - 代价：如果安装字体的程序没有广播 `WM_FONTCHANGE`，运行中新装的字体要重启 Plume 才能用上。GPUI 本身也会把"找不到"的结果缓存起来，所以对已经查过的字体族，原来的重扫本来也不起作用。

### 3.3.3 最小化后私有内存多约 7 MB 的排查（2026-12-16）

- **原因：GPUI 0.3.0 推迟了图片纹理的释放，而最小化的窗口不再出帧**。
  - 旧 `gpui-pre 0.3.15` 的 `Window::drop_image` 立即从图集移除图片。GPUI 0.3.0 新增了窗口级 `WindowImageAtlasCache`：图片如果出现在上一帧或正在构建的一帧里，`drop_image` 只给它打上"不活跃时回收"的标记，等以后某一帧画完（`finish_frame`）发现它没再被画，才真正移除。
  - Plume 最小化时会释放图片（`ReclaimTier::WindowMinimize` → `drain_dropped_images` → `drop_image`），但最小化前屏幕上正显示的图片都在上一帧里。窗口最小化后不再出帧，这些图片纹理就一直留在图集里，直到恢复窗口。
  - 测试文档里的 1200×675 图片按 RGBA 计约 3.2 MB 一份，加上 Mermaid、公式等渲染出的图片，正好对上多出来的内存。
- **修复（P11）**：渲染器的 `suspend_for_minimize` 先解绑 SRV，再用 `AtlasState::remove_where` 移除全部 `AtlasKey::Image` 图块并 `Flush`。字形页本来就在同一时刻清空，恢复窗口时已有的强制重绘（P9）会把所有视图重画一遍；`paint_image` 通过 `get_or_insert_with` 查图集，缺了就从 `RenderImage` 重新上传。GPUI 的图片缓存之后再移除一个已经不存在的键是空操作。新增单元测试 `test_release_image_tiles_frees_images_and_keeps_glyphs`。
- **验证**（media 文档，启动 → 最小化 6 秒 → 恢复，各 3 次）：

  | 构建 | 最小化后私有内存 (MB) | 最小化后 GPU 共享内存 (MB) |
  |---|---|---|
  | main | 84.2 / 89.5 / 89.4 | 16.9 / 17.3 / 17.3 |
  | 新分支，未修复 | 99.7 / 95.5 / 95.8 | 24.0 / 23.9 / 23.9 |
  | 新分支，已修复 | 88.7 / 84.3 / 84.8 | 13.2 / 12.8 / 13.2 |

  修复后比 main 还略低；恢复后截图里图片、Mermaid 与公式都正常显示，GPU 共享内存回到约 60 MB。

### 3.4 只改行为、需要人工回归的点

- 输入框变只读/禁用时清空撤销历史（查找框、重命名框等）。
- 单行输入框粘贴多行时换行变空格（查找框、命令面板）。
- 焦点切换时滚动区域自动滚到焦点控件，无法关闭（设置页、文件树）。
- `TextView` 行内图片改为基线对齐（编辑器 `RenderContext` 内的行内图片、公式）。

## 4. 实施步骤

在新分支上进行（实际分支：`claude/gpui-kit-1-0-d90d92`），每一步单独提交，便于二分定位与回滚。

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
| 8. 收尾 | 删除 `vendor/gpui-pre-windows-0.3.15`；更新 `THIRD_PARTY_NOTICES.txt`（新 crate 的许可证）、`docs/design/HOT_UPDATE_DESIGN.md` 中的版本基线、双语 CHANGELOG | PR 可合并 |

## 5. 验证清单

### 5.1 已自动验证（2026-12-16，Windows 11 Home / i7-1255U / Iris Xe 核显 60Hz / 16GB）

- ✅ `cargo check`：通过，无警告。
- ✅ `cargo clippy --all-targets`：24 条警告，与 `main@87bb234` 用同一工具链跑出的结果逐行相同，**没有新增警告**（均为早已存在的白板、图片重采样等代码的 lint）。
- ✅ `cargo test`：Plume 616 通过、9 忽略；vendor crate：`gpui_renderer_d3d11` 7 个图集测试（含旧补丁的独占纹理、字形图集回收测试，以及官方的超大图块、小图块频繁增删测试）、`gpui_platform_windows` 26 个测试全部通过。图集测试在真实的 WARP D3D11 设备上运行（临时改成设备创建失败即报错验证过，不是空跑）。
- ✅ `cargo tree -i gpui-pre` 无结果；`cargo tree -d` 中没有重复的 `gpui*` crate；`[patch.crates-io]` 两个新路径都被使用，无 "patch was not used" 警告。
- ✅ **启动与运行（release 构建，独立 `APPDATA` / `USERNAME`，不影响本机已有的 Plume）**：与同机 `main@87bb234` 的 release 构建逐项对比：

  | 项目 | main（gpui-kit 0.12） | 本分支（gpui-kit 1.0） |
  |---|---|---|
  | 首帧（距进程创建） | 286 ms | 331–414 ms（首次冷启动 414，之后 331–354） |
  | 空闲 5 秒内工作区出帧数 | 0 | 0 |
  | 空闲 CPU（5 秒平均，单核百分比） | 0–0.6% | 0–0.6% |
  | 主页 Private / GPU 共享内存 | 77.1 MB / 45.0 MB | 77.6 MB / 45.0 MB |
  | 最小化 6 秒后 Private / GPU 共享内存 | 64.2 MB / 12.2 MB | 64.6 MB / 12.2 MB |
  | 恢复后 GPU 共享内存、画面 | 35.6 MB，完整 | 35.8 MB，完整（截图核对） |

  结论：按需出帧（P6）仍然生效（空闲不出帧）；最小化挂起（P5）与恢复重绘（P9）行为与旧补丁一致，进程存活、恢复后画面完整。首帧单次测量略慢，次数太少不足以下结论，见下方 A/B。
- ✅ **`PLUME_GPUI_LEGACY_DWRITE=1`**（Server 2016 字体路径）：可启动，首帧 341 ms，界面截图与默认路径一致，空闲不出帧。
- ✅ **UI 缩放启动值（P8）**：分别写入 `ui_scale` = `system` / `auto` / `compact80` 的设置文件启动，截图中界面按 1.5× / 1.375× / 1.2× 渲染（本机系统缩放 150%），说明 `PLUME_UI_SCALE_SPEC` → `effective_ui_scale` 链路生效。运行时切换走的 `WM_GPUI_UI_SCALE_CHANGED` 未自动验证。
- ⚠️ **A/B 基准**（`scripts/benchmark.ps1 -Runs 2 -IdleSeconds 15 -MinimizedSeconds 10 -Only single-small,single-media`，同一台 i7-1255U / Iris Xe / 59 Hz 笔记本，main@87bb234 与本分支均为 release 构建，下表为两次运行中位数；原始数据见 `docs/benchmark/benchmark-results-2026-12-16-gpui-kit-1.0-ab.json`）：

  | 指标 | single-small main | single-small 新 | single-media main | single-media 新 |
  |---|---|---|---|---|
  | 窗口出现 (ms) | 170.5 | 287.5 | 216.5 | 319.0 |
  | 首帧 (ms) | 319.9 | 415.5 | 397.3 | 494.0 |
  | 加载 CPU (ms) | 461 | 500 | 500 | 609.5 |
  | 空闲 CPU (%) / 空闲帧率 | 0.26 / 0 | 0.05 / 0 | 0.05 / 0 | 0.0 / 0 |
  | 私有内存 (MB) | 87.2 | 93.1 | 108.6 | 108.7 |
  | 工作集 (MB) | 64.9 | 128.4 | 137.1 | 137.5 |
  | GPU 共享内存 (MB) | 55.5 | 61.2 | 70.1 | 69.9 |
  | 输入延迟 P50 / P95 (ms) | 3.46 / 5.04 | 2.89 / 4.46 | 3.10 / 5.20 | 3.52 / 4.89 |
  | 滚动帧耗时 P95 (ms) | 6.36 | 3.60 | 3.58 | 4.43 |
  | 最小化 CPU (%) / 帧率 | 0.15 / 0 | 0.08 / 0 | 0.08 / 0 | 0.16 / 0 |
  | 最小化私有内存 (MB) | 81.7 | 81.1 | 93.4 | 101.0 |
  | 峰值私有内存 (MB) | 117.4 | 118.2 | 151.0 | 152.2 |

  结论（仅两次运行、笔记本环境噪声大；下面三项回退已在 3.3.2、3.3.3 排查）：
  - 空闲与最小化均不出帧、CPU 接近 0，按需出帧与最小化挂起没有退化；输入延迟、滚动帧耗时处于同一量级（两边互有胜负）。
  - **启动变慢**：表中窗口出现与首帧慢约 100 ms，原因是 gpui-component 1.0 启动时解析不存在的字体族，触发 DirectWrite 重扫系统字体（约 80 ms）。已用 P10 修复，修复后与 main 持平，见 3.3.2。表中数据是修复前测的。
  - **single-small 工作集翻倍**：统计假象。main 有一次采样时工作集刚被系统修剪（2.2 MB），两次取中位数才得出 64.9 MB；实际两边都在 128–147 MB，见 3.3.2。
  - **single-media 最小化后私有内存多约 7 MB**：GPUI 0.3.0 推迟释放上一帧画过的图片，最小化后不出帧，图片纹理一直留着。已用 P11 修复，修复后低于 main，见 3.3.3。表中数据是修复前测的。
  - 滚动 FPS 列受笔记本后台负载影响波动很大（同一构建两次可差一倍），未列入表格。
- ✅ **完整 A/B 基准（2026-12-17，合并前验收）：没有性能回退。** 同一台 i7-1255U / Iris Xe / 59 Hz 笔记本，`main@87bb234` 对比本分支 `ed7a142`（含 P10、P11），均为本机 release 构建；`scripts/benchmark.ps1` 全部 7 个场景各 1 轮预热 + 5 轮逐轮交替，单文件小 / 大、多文件小再加测 8 轮；另做最小化 GPU 内存、反复最小化 / 恢复、加载里程碑等补充探针，以及 `perf_benchmark_suite` 两边各 5 次。完整结果与方法见 [`BENCHMARK.zh-CN.md` 第六部分](../BENCHMARK.zh-CN.md#六2026-12-17-复测gpui-kit-10-升级-ab核显笔记本)，原始数据 `docs/benchmark/benchmark-results-2026-12-17-gpui-kit-1.0-full.json`。

  | 重点（中位数，main → 本分支） | 结果 |
  |---|---|
  | 空闲 / 最小化出帧（P6） | 各场景两边相同：前台空闲 0 或约 1.8 帧/秒（光标闪烁），最小化 0 帧；空闲与最小化 CPU、唤醒都在噪声内 |
  | 窗口出现 / 首帧（P10） | 全部场景持平，如单文件小 263 → 263 ms / 366 → 374 ms、富内容 156 → 157 / 322 → 320 ms（噪声内） |
  | 最小化后 Private（P5 / P11） | 有文档的场景都低 4–6 MB，如富内容 90.9 → 85.9 MB、10 × 1 MB 95.0 → 89.2 MB |
  | 最小化后 GPU 共享内存 | 富内容 16.9 → 12.8 MB、10 × 1 MB 16.8 → 12.7 MB，空启动 12.2 → 12.2 MB |
  | 反复最小化 / 恢复 8 次 | main 每次增长约 3 MB（恢复后 131 → 151–155 MB，GPU 共享 83 MB）；本分支第一次后持平（134–135 MB，GPU 共享 61 MB） |
  | 打字延迟 P50 / P95 | 噪声内，如单文件小 8 轮 4.6 / 7.6 → 4.1 / 7.0 ms、单文件大 6.7 / 10.4 → 6.5 / 10.1 ms |
  | 滚动帧耗时 P95 / 切换标签延迟 | 噪声内，滚动帧耗时普遍略低；没有一帧超过 16.7 ms |
  | 进程内微基准 | 14 项全部在噪声内 |

  排查过、确认不是回退的三项：
  - **多文件小（20 × 10 KB）文档就绪 +30 / +47 ms（两遍）**：20 个文件按后台解析完成顺序分批装入，每批一帧；两边每批耗时相同（约 30 ms），加载期间逐帧耗时相同，总耗时取决于分成几批（7–19 批，两边分布相同），是调度上的随机性。
  - **富内容峰值 Private +3.4 MB**：加载峰值、滚动峰值两边相同；差别来自脚本最后的最小化 → 恢复——P11 最小化时清掉图片纹理，恢复时重新上传，恢复后多约 3.5 MB，但只发生一次；main 则每循环一次涨约 3 MB。
  - **第一遍打字延迟 P99 偏高（13 ms）**：来自单轮扰动（同一轮空闲阶段也异常），第二遍 8 轮未复现。

### 5.2 待人工验证（真机）

**Windows 11 真机**
- 冷启动、打开大文档、标签切换、所见即所得编辑、源码模式、白板、导出（HTML / DOCX / PDF）、Mermaid、公式。
- **120Hz 及以上显示器的帧节奏**：本机是 60Hz 核显，无法验证"连续帧每窗口 7.5ms 上限 / 180Hz 下跳帧到 90fps"。需在 180Hz 台式机上用 `scripts/benchmark.ps1` 对 main 与本分支做 A/B（命令见 `docs/BENCHMARK.zh-CN.md` 第六部分），并与 `docs/benchmark/benchmark-results-2026-12-15-desktop-frame-pacing.json` 对比（重点：空闲唤醒、打字延迟、滚动帧耗时与 FPS）。2026-12-17 的 59 Hz 笔记本完整 A/B 已确认其余指标没有回退。
- 触控板双指滚动与惯性（P7，本机无法自动模拟 Direct Manipulation 手势）。
- 最小化 → 恢复：在独显机器上确认显存回落；恢复后画面完整无残影，图片、动图（GIF）重新上传时无闪烁或空白（P11 最小化时会清掉图片纹理；本机已自动验证进程存活与恢复后截图，见 5.1、3.3.3；核显上反复最小化 / 恢复 8 次内存与 GPU 共享内存不增长，见 5.1 完整 A/B）。
- 长时间编辑后图集回收：字形重新填充无闪烁、无缺字（回收逻辑改用 `remove_where`，需重点看）。
- UI 缩放：设置页逐档运行时切换（跟随系统 / 智能 / 70%–150%，走 `WM_GPUI_UI_SCALE_CHANGED`），多显示器不同 DPI 间拖动窗口。本机只自动验证了启动时 `PLUME_UI_SCALE_SPEC` 生效。
- PopUp 窗口（菜单、浮层）样式正确，无标题栏闪现（P4 代码已平移，未在运行中打开菜单核对）。
- 热更新交接：用 v0.5.2 热更新到新版本，确认状态快照还原正常（`open_window` 之后的还原逻辑已移入异步任务，需实测 READY 信号与零空窗切换）。
- 图片下载与更新检查（`WinHttpClient` 实现的 `HttpClient` trait 换成了官方 `gpui` 版本，编译通过但未实测网络）。
- 字体（P10）：代码块、源码模式等用到的等宽字体与中文字体回退显示正常；未安装 Plume 字体回退链里某款字体的机器上，Plume 运行中补装它，确认不用重启就能用上（依赖安装程序广播 `WM_FONTCHANGE`）。
- 3.4 节的行为变化逐项回归。

**Windows Server 2016 / 1607**
- 真机或虚拟机启动、编辑、字体显示（内存字体不可用时回退系统字体）；DXGI 1.2（`IDXGIFactory2`）与无 ICU 路径没有测试环境。本机只验证了 `PLUME_GPUI_LEGACY_DWRITE=1` 可启动并正常出帧（见 5.1）。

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
