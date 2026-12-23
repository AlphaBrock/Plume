<#
.SYNOPSIS
  Plume 端到端性能基准：启动真实 Plume.exe，按场景测量加载、空闲、打字、滚动、切换标签、最小化与关闭后的
  CPU、内存（含 GPU 显存与子进程）、帧耗时和输入延迟。

.DESCRIPTION
  每轮启动都使用独立的 USERNAME / APPDATA / LOCALAPPDATA，既不会把文件转交给已在运行的 Plume，
  也不会读到上一轮的会话与恢复文件。应用在设置 PLUME_BENCH_LOG 后记录里程碑（距进程创建的毫秒数）：
    first_frame   首帧（小文档在窗口创建时同步解析，标 with_doc，首帧即已渲染）
    doc_ready     其余每个文件（含转到后台解析的大文档）解析完成、装入标签后的下一帧
    frame <ms>    工作区每画完一帧记一次：从 render 开始到元素树最后一个元素 paint 结束的耗时（UI 线程 CPU 时间，不含 GPU 提交与等垂直同步）
    input <种类>  收到要测延迟的输入（type 打字 / tab 切换标签）
    input_paint   这次输入的结果已画进的那一帧 paint 结束
  每个场景按 Steps 里列的阶段依次跑，见脚本末尾的场景表：
    加载 → 空闲 → 打字 → 滚动 → 切换标签 → 最小化 → 关闭全部标签
    白板（打开 → 空闲 → 平移 → 缩放 → 近处平移 → 拖动 → 手绘 → 关闭）、反复开关白板、反复保存、AI 工具调用、反复操作看内存是否增长
  每个场景先各跑 1 轮只加载的预热（填好系统文件缓存），再取 -Runs 轮。给多个 -Exe 时按轮交替运行各个构建（A/B），机器条件相同。

  默认在单独的 Win32 桌面里运行：测试窗口不出现在当前桌面上，不抢焦点，也收不到使用者的按键。加 -Visible 才在当前桌面运行。
  每轮开始前等到没有编译任务、系统其他负载低于 25%。

.EXAMPLE
  cargo build --release
  pwsh -File scripts/benchmark.ps1 -Runs 5
  pwsh -File scripts/benchmark.ps1 -Exe old\Plume.exe,target\release\Plume.exe -Label old,new -Only single-large
#>
param(
    [string[]]$Exe = @((Join-Path $PSScriptRoot '..\target\release\Plume.exe')),
    [string[]]$Label = @(),
    [int]$Runs = 5,
    [int]$IdleSeconds = 30,
    [int]$MinimizedSeconds = 20,
    [int]$ScrollTicks = 150,
    [int]$TypeChars = 100,
    [int]$TypeIntervalMs = 100,
    [int]$TabSwitches = 20,
    [string]$OutDir = (Join-Path ([IO.Path]::GetTempPath()) 'plume-bench'),
    [string]$FixtureDir = '',
    [string[]]$Only = @(),
    # 每个阶段结束时截一张窗口图，检查脚本点对了地方（会影响内存数字，正式测量时不要开）
    [switch]$Screenshots,
    [switch]$Visible
)

$ErrorActionPreference = 'Stop'

# ---------------------------------------------------------------- 换到单独的桌面上重新运行自己
if (-not $Visible) {
    Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices; using System.Text;
public static class BenchDesktop {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct SI {
        public int cb; public string r; public string desktop; public string title;
        public int x, y, xs, ys, xc, yc, fill, flags; public short show, r2; public IntPtr r3, hin, hout, herr; }
    [StructLayout(LayoutKind.Sequential)] struct PI { public IntPtr hp, ht; public int pid, tid; }
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern IntPtr CreateDesktopW(string n, IntPtr d, IntPtr m, int f, uint a, IntPtr s);
    [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr h);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr a, IntPtr b, bool inherit, uint flags, IntPtr env, string dir, ref SI si, out PI pi);
    static IntPtr desktop;
    public static int Start(string cmd, string dir) {
        string name = "plumebench" + Environment.ProcessId;
        desktop = CreateDesktopW(name, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero);
        if (desktop == IntPtr.Zero) throw new Exception("CreateDesktop failed: " + Marshal.GetLastWin32Error());
        SI si = new SI(); si.cb = Marshal.SizeOf(typeof(SI)); si.desktop = "winsta0\\" + name; PI pi;
        if (!CreateProcessW(null, new StringBuilder(cmd), IntPtr.Zero, IntPtr.Zero, false, 0x08000000, IntPtr.Zero, dir, ref si, out pi))
            throw new Exception("CreateProcess failed: " + Marshal.GetLastWin32Error());
        return pi.pid;
    }
    public static void Close() { CloseDesktop(desktop); }
}
'@
    New-Item -ItemType Directory -Force $OutDir | Out-Null
    $console = Join-Path $OutDir 'console.log'
    $argFile = Join-Path $OutDir 'relaunch.ps1'
    $quote = { param($v) "'" + ([string]$v).Replace("'", "''") + "'" }
    $splat = foreach ($kv in $PSBoundParameters.GetEnumerator()) {
        $v = if ($kv.Value -is [switch]) { '$' + $kv.Value.IsPresent } elseif ($kv.Value -is [array]) { '@(' + (($kv.Value | ForEach-Object { & $quote $_ }) -join ',') + ')' } else { & $quote $kv.Value }
        "    $($kv.Key) = $v"
    }
    @('$a = @{', $splat, '    Visible = $true', '}', 'try {',
        "    & $(& $quote $PSCommandPath) @a *> $(& $quote $console)",
        "} catch { `$_ | Out-String | Add-Content $(& $quote $console); exit 1 }") | Set-Content -Encoding utf8 $argFile
    Remove-Item $console -ErrorAction SilentlyContinue
    $child = Get-Process -Id ([BenchDesktop]::Start("`"$((Get-Process -Id $PID).Path)`" -NoProfile -ExecutionPolicy Bypass -File `"$argFile`"", (Get-Location).Path))
    $null = $child.Handle
    $shown = 0
    while ($true) {
        $done = $child.HasExited
        if (Test-Path $console) {
            $fs = [IO.FileStream]::new($console, 'Open', 'Read', 'ReadWrite')
            try { $text = [IO.StreamReader]::new($fs).ReadToEnd() } finally { $fs.Dispose() }
            if ($text.Length -gt $shown) { Write-Host $text.Substring($shown) -NoNewline; $shown = $text.Length }
        }
        if ($done) { break }
        Start-Sleep -Milliseconds 500
    }
    [BenchDesktop]::Close()
    exit $child.ExitCode
}

$Exe = @($Exe | ForEach-Object { $_ -split ',' } | Where-Object { $_ } | ForEach-Object { (Resolve-Path $_).Path })
$Label = @($Label | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
if ($Label.Count -ne $Exe.Count) { $Label = @(for ($i = 0; $i -lt $Exe.Count; $i++) { if ($Exe.Count -eq 1) { 'plume' } else { "build$i" } }) }

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class BenchWin {
    public delegate bool EnumProc(IntPtr hwnd, IntPtr lp);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr lp);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr hwnd, uint cmd);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hwnd, out RECT r);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
    [DllImport("user32.dll")] public static extern uint GetGuiResources(IntPtr hProcess, uint flags);
    [DllImport("kernel32.dll")] public static extern bool GetProcessIoCounters(IntPtr hProcess, out IO_COUNTERS c);
    [DllImport("kernel32.dll")] public static extern bool GetSystemTimes(out long idle, out long kernel, out long user);
    [DllImport("kernel32.dll")] public static extern bool QueryProcessCycleTime(IntPtr hProcess, out ulong cycles);
    [DllImport("psapi.dll")] static extern bool GetProcessMemoryInfo(IntPtr hProcess, ref MEM_EX2 m, int cb);
    [DllImport("user32.dll")] static extern bool AttachThreadInput(uint from, uint to, bool attach);
    [DllImport("user32.dll")] static extern bool SetKeyboardState(byte[] state);
    [DllImport("user32.dll")] static extern uint MapVirtualKeyW(uint code, uint type);
    [StructLayout(LayoutKind.Sequential)] struct MSG { public IntPtr hwnd; public uint message; public IntPtr w, l; public uint time; public int x, y; }
    [DllImport("user32.dll")] static extern bool PeekMessageW(out MSG m, IntPtr hwnd, uint min, uint max, uint remove);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [StructLayout(LayoutKind.Sequential)] struct MEM_EX2 {
        public int cb; public uint faults;
        public UIntPtr peakWs, ws, qpp, qp, qnpp, qnp, pagefile, peakPagefile, priv, privWs; public ulong sharedCommit; }

    // 私有工作集：任务管理器「内存」一列显示的就是它。旧系统不支持时返回 0
    public static ulong PrivateWs(IntPtr hProcess) {
        MEM_EX2 m = new MEM_EX2(); m.cb = Marshal.SizeOf(typeof(MEM_EX2));
        return GetProcessMemoryInfo(hProcess, ref m, m.cb) ? m.privWs.ToUInt64() : 0;
    }

    [DllImport("ntdll.dll")] static extern int NtQuerySystemInformation(int cls, IntPtr buf, int len, out int need);

    // 进程所有线程累计的上下文切换次数：两次相减就是这段时间里线程被唤醒的次数（衡量空闲能耗的常用指标）。
    // 直接读系统的进程表，几毫秒一次；WMI 的同名计数器一次要好几秒，会把窗口外的唤醒也算进来
    public static long ContextSwitches(int pid) {
        int len = 1 << 21, need;
        while (true) {
            IntPtr buf = Marshal.AllocHGlobal(len);
            try {
                int status = NtQuerySystemInformation(5, buf, len, out need);
                if (status == unchecked((int)0xC0000004)) { len = need + (1 << 18); continue; }
                if (status != 0) return 0;
                IntPtr at = buf;
                while (true) {
                    if (Marshal.ReadIntPtr(at, 0x50).ToInt64() == pid) {
                        long sum = 0; int threads = Marshal.ReadInt32(at, 4);
                        for (int i = 0; i < threads; i++) sum += (uint)Marshal.ReadInt32(at, 0x100 + i * 80 + 64);
                        return sum;
                    }
                    int next = Marshal.ReadInt32(at, 0);
                    if (next == 0) return 0;
                    at = IntPtr.Add(at, next);
                }
            } finally { Marshal.FreeHGlobal(buf); }
        }
    }

    // 应用用 GetKeyState 看修饰键，投递的消息带不上。按着的时候把本线程和窗口线程的输入状态连在一起、改键盘状态，
    // 窗口那边就看得到按下的 Ctrl / Shift；只影响测试实例的窗口线程。都松开时断开
    static uint attached;
    public static bool Modifiers(IntPtr hwnd, bool ctrl, bool shift) {
        uint pid, target = GetWindowThreadProcessId(hwnd, out pid), self = GetCurrentThreadId();
        MSG m; PeekMessageW(out m, IntPtr.Zero, 0, 0, 0);   // 本线程要先有消息队列才能连
        if (attached != target) { if (!AttachThreadInput(self, target, true)) return false; attached = target; }
        byte[] keys = new byte[256];
        if (ctrl) { keys[0x11] = 0x80; keys[0xA2] = 0x80; }
        if (shift) { keys[0x10] = 0x80; keys[0xA0] = 0x80; }
        bool ok = SetKeyboardState(keys);
        if (!ctrl && !shift) { AttachThreadInput(self, target, false); attached = 0; }
        return ok;
    }

    public static void Key(IntPtr hwnd, int vk) {
        long scan = (long)MapVirtualKeyW((uint)vk, 0) << 16;
        PostMessage(hwnd, 0x0100, new IntPtr(vk), new IntPtr(scan | 1));
        PostMessage(hwnd, 0x0101, new IntPtr(vk), new IntPtr(scan | 0xC0000001L));
    }

    public static void Mouse(IntPtr hwnd, uint msg, int keys, int x, int y) { PostMessage(hwnd, msg, new IntPtr(keys), Lp(x, y)); }

    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct IO_COUNTERS {
        public ulong ReadOps, WriteOps, OtherOps, ReadBytes, WriteBytes, OtherBytes;
    }

    public static IntPtr FindMainWindow(int pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h) && GetWindow(h, 4) == IntPtr.Zero) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    static IntPtr Lp(int x, int y) { return new IntPtr(((long)(y & 0xFFFF) << 16) | (long)(x & 0xFFFF)); }

    // 在窗口正中滚一格，down 是往下偏多少像素
    public static void Wheel(IntPtr hwnd, int delta, int down = 0) {
        RECT r; GetWindowRect(hwnd, out r);
        int x = (r.Left + r.Right) / 2, y = (r.Top + r.Bottom) / 2 + down;
        long w = ((long)(short)delta << 16) & 0xFFFF0000L;
        PostMessage(hwnd, 0x020A, new IntPtr(w), Lp(x, y));
    }

    // 客户区坐标（物理像素）
    public static void Click(IntPtr hwnd, int x, int y) {
        PostMessage(hwnd, 0x0200, IntPtr.Zero, Lp(x, y));
        PostMessage(hwnd, 0x0201, new IntPtr(1), Lp(x, y));
        PostMessage(hwnd, 0x0202, IntPtr.Zero, Lp(x, y));
    }

    public static void MiddleClick(IntPtr hwnd, int x, int y) {
        PostMessage(hwnd, 0x0200, IntPtr.Zero, Lp(x, y));
        PostMessage(hwnd, 0x0207, new IntPtr(0x10), Lp(x, y));
        PostMessage(hwnd, 0x0208, IntPtr.Zero, Lp(x, y));
    }

    public static void Char(IntPtr hwnd, char c) { PostMessage(hwnd, 0x0102, new IntPtr(c), new IntPtr(1)); }
    public static void SysCommand(IntPtr hwnd, int cmd) { PostMessage(hwnd, 0x0112, new IntPtr(cmd), IntPtr.Zero); }
}
'@
# 坐标、窗口尺寸都按物理像素取
[BenchWin]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null
$CpuCount = [Environment]::ProcessorCount
# 时间戳计数器的频率：QueryProcessCycleTime 按它计数，换算成 CPU 占用比 15.6 ms 一格的 CPU 时间细得多
$TscMHz = [double][Microsoft.Win32.Registry]::GetValue('HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\CentralProcessor\0', '~MHz', 0)

# ---------------------------------------------------------------- 测试文档（与 src/tests/perf_tests.rs::make_rich_markdown 同构）
function New-RichMarkdown([int]$TargetBytes, [int]$Seed) {
    $sb = [Text.StringBuilder]::new($TargetBytes + 4096)
    [void]$sb.Append("---`ntitle: `"性能测试文档 #$Seed`"`ntags: [perf, benchmark, plume]`n---`n`n# 架构设计与性能测试文档 #$Seed`n`n[TOC]`n`n")
    $s = 0
    while ([Text.Encoding]::UTF8.GetByteCount($sb.ToString()) -lt $TargetBytes) {
        for ($k = 0; $k -lt 50; $k++, $s++) {
            [void]$sb.Append("## $($Seed + 1).$s 模块设计与实现细节`n`n")
            [void]$sb.Append("在桌面端 Markdown 编辑器中，**即时渲染**、*行内样式*、``等宽代码`` 与 ==高亮文本== 需要在大文档场景下保持毫秒级响应，同时确保 [项目主页](https://github.com/AlphaBrock/Plume) 链接与脚注[^1] 完整往返。`n`n")
            [void]$sb.Append("> [!TIP]`n> 第 $s 节提示块：虚拟化排版仅渲染视口上下一屏以内的块，避免长文档全量重排。`n`n")
            [void]$sb.Append("- [x] 完成后台异步扫描与解析`n- [ ] 验证多标签页内存与延迟分位数`n  - 嵌套子项说明与增量字数缓存验证`n`n")
            if ($s % 3 -eq 0) {
                [void]$sb.Append("``````rust`npub fn compute_latency(samples: &mut [f64]) -> f64 {`n    samples.sort_by(|a, b| a.total_cmp(b));`n    samples[(samples.len() * 99) / 100]`n}`n```````n`n")
            }
            if ($s % 4 -eq 0) {
                [void]$sb.Append("| 场景 | P55 | P95 | P99 |`n| :--- | ---: | ---: | ---: |`n| 目录树扫描 | 2.1 ms | 3.4 ms | 4.8 ms |`n| 标签切换 | 1.5 ms | 2.8 ms | 4.1 ms |`n`n")
            }
            if ($TargetBytes -lt 64KB -and [Text.Encoding]::UTF8.GetByteCount($sb.ToString()) -ge $TargetBytes) { break }
        }
    }
    [void]$sb.Append("[^1]: 性能压测合成文档脚注。`n")
    $sb.ToString()
}

# 富内容文档：同样的开头（打字阶段点的是 H1），之后每节一张 Mermaid 图、一个公式块与行内公式、一张本地图片、代码块和表格
function New-MediaMarkdown([string]$Dir, [int]$Sections) {
    $img = Join-Path $Dir 'figure.png'
    if (-not (Test-Path $img)) {
        Add-Type -AssemblyName System.Drawing
        $bmp = [Drawing.Bitmap]::new(1200, 675)
        $g = [Drawing.Graphics]::FromImage($bmp)
        for ($y = 0; $y -lt 675; $y += 15) {
            $c = [Drawing.Color]::FromArgb(255, (40 + $y % 200), (90 + $y * 3 % 150), 200)
            $g.FillRectangle([Drawing.SolidBrush]::new($c), 0, $y, 1200, 15)
        }
        $g.Dispose(); $bmp.Save($img, [Drawing.Imaging.ImageFormat]::Png); $bmp.Dispose()
    }
    $sb = [Text.StringBuilder]::new()
    [void]$sb.Append("---`ntitle: `"富内容测试文档 #1`"`ntags: [perf, media]`n---`n`n# 架构设计与性能测试文档 #1`n`n")
    $kinds = @(
        "flowchart LR`n    A[客户端] --> B{网关}`n    B -->|鉴权通过| C[订单服务]`n    B -->|拒绝| D[返回 401]`n    C --> E[(数据库)]",
        "sequenceDiagram`n    participant U as 用户`n    participant S as 服务`n    U->>S: 提交请求`n    S-->>U: 返回结果",
        "classDiagram`n    class Document {`n      +blocks: Vec`n      +parse()`n    }`n    Document <|-- Markdown",
        "stateDiagram-v2`n    [*] --> 草稿`n    草稿 --> 审核`n    审核 --> 发布`n    发布 --> [*]",
        "pie title 资源占用`n    `"文本`" : 55`n    `"图片`" : 30`n    `"图表`" : 15"
    )
    for ($s = 0; $s -lt $Sections; $s++) {
        [void]$sb.Append("## 1.$s 富内容小节`n`n行内公式 `$E = mc^2`$ 与 `$\sum_{i=1}^{n} x_i`$ 混排在段落里，**粗体**与 ``代码`` 也在。`n`n")
        [void]$sb.Append("``````mermaid`n$($kinds[$s % $kinds.Count])`n```````n`n")
        [void]$sb.Append("`$`$`n\int_0^{\infty} e^{-x^2}\,dx = \frac{\sqrt{\pi}}{2} + $s`n`$`$`n`n")
        if ($s % 2 -eq 0) { [void]$sb.Append("![示意图 $s](figure.png)`n`n") }
        [void]$sb.Append("``````python`ndef p99(samples):`n    samples.sort()`n    return samples[len(samples) * 99 // 100]`n```````n`n")
        [void]$sb.Append("| 指标 | 数值 |`n| :--- | ---: |`n| 帧耗时 | $s ms |`n`n")
    }
    $sb.ToString()
}

function New-Fixtures([string]$Dir, [string]$Tag, [int]$Count, [int]$Bytes) {
    $sub = Join-Path $Dir $Tag
    New-Item -ItemType Directory -Force $sub | Out-Null
    $utf8 = [Text.UTF8Encoding]::new($false)
    1..$Count | ForEach-Object {
        $p = Join-Path $sub ('doc-{0:D3}.md' -f $_)
        if (-not (Test-Path $p)) { [IO.File]::WriteAllText($p, (New-RichMarkdown $Bytes $_), $utf8) }
        $p
    }
}

function New-MediaFixture([string]$Dir) {
    $sub = Join-Path $Dir 'media'
    New-Item -ItemType Directory -Force $sub | Out-Null
    $p = Join-Path $sub 'doc-001.md'
    if (-not (Test-Path $p)) { [IO.File]::WriteAllText($p, (New-MediaMarkdown $sub 30), [Text.UTF8Encoding]::new($false)) }
    $p
}

# 英文文档：约 3% 的词拼错，给拼写检查用
function New-EnglishFixture([string]$Dir) {
    $sub = Join-Path $Dir 'english'; New-Item -ItemType Directory -Force $sub | Out-Null
    $p = Join-Path $sub 'doc-001.md'
    if (Test-Path $p) { return $p }
    $words = 'the editor keeps every document in memory while the user moves between tabs and scrolls through long pages of notes about performance measurement rendering latency storage network design review schedule project meeting customer feedback release quality testing automation'.Split(' ')
    $typos = 'documnet', 'performence', 'recieve', 'seperate', 'definately', 'occured', 'enviroment', 'accross'
    $rnd = [Random]::new(7); $sb = [Text.StringBuilder]::new()
    # 开头和其他文档一样高，打字阶段才点得到标题
    [void]$sb.Append("---`ntitle: `"English notes`"`ntags: [perf, english]`n---`n`n# Architecture and performance notes`n`n")
    for ($s = 0; $sb.Length -lt 1MB; $s++) {
        [void]$sb.Append("## Section $s`n`n")
        for ($k = 0; $k -lt 3; $k++) {
            $line = for ($w = 0; $w -lt 70; $w++) { if ($rnd.Next(100) -lt 3) { $typos[$rnd.Next($typos.Count)] } else { $words[$rnd.Next($words.Count)] } }
            [void]$sb.Append(($line -join ' ') + ".`n`n")
        }
    }
    [IO.File]::WriteAllText($p, $sb.ToString(), [Text.UTF8Encoding]::new($false))
    $p
}

# 工作区：40 个文件夹 × 50 篇笔记，每篇约 3 KB，笔记之间用双链互相引用，每 20 篇引用一次 index.md
function New-WorkspaceFixture([string]$Dir) {
    $root = Join-Path $Dir 'workspace'
    $index = Join-Path $root 'index.md'
    if (Test-Path $index) { return $root }
    $utf8 = [Text.UTF8Encoding]::new($false)
    $body = (New-RichMarkdown 2KB 1) -replace '\[\^1\]', ''
    for ($n = 0; $n -lt 2000; $n++) {
        $folder = Join-Path $root ('folder-{0:D2}' -f [int][math]::Floor($n / 50))
        if ($n % 50 -eq 0) { New-Item -ItemType Directory -Force $folder | Out-Null }
        $links = "参见 [[note-{0:D4}]] 与 [[note-{1:D4}]]。" -f (($n * 7 + 1) % 2000), (($n * 13 + 5) % 2000)
        if ($n % 20 -eq 0) { $links += ' 汇总在 [[index]]。' }
        [IO.File]::WriteAllText((Join-Path $folder ('note-{0:D4}.md' -f $n)), "# 笔记 $n`n`n$links`n`n$body", $utf8)
    }
    [IO.File]::WriteAllText($index, (New-RichMarkdown 10KB 1), $utf8)
    $root
}

# 白板：每 10 个元素一组（带字矩形、菱形、椭圆、便签、文字、手绘线、连线），排成网格；最上面正中放一个实心矩形给拖动阶段用
function New-BoardScene([int]$Count, [int]$Images = 0, [int]$Seed = 1) {
    $el = [Collections.Generic.List[object]]::new()
    $files = [ordered]@{}
    $colors = '#a5d8ff', '#b2f2bb', '#ffec99', '#ffc9c9', '#d0bfff'
    $new = {
        param($id, $type, $x, $y, $w, $h, $extra)
        $e = [ordered]@{ id = $id; type = $type; x = $x; y = $y; width = $w; height = $h; angle = 0; strokeColor = '#1e1e1e'; backgroundColor = 'transparent'
            fillStyle = 'hachure'; strokeWidth = 2; strokeStyle = 'solid'; roughness = 1; opacity = 100; roundness = $null; seed = $el.Count * 7919 + $Seed; version = 1
            versionNonce = 1; isDeleted = $false; groupIds = @(); frameId = $null; boundElements = $null; updated = 1; link = $null; locked = $false }
        foreach ($k in $extra.Keys) { $e[$k] = $extra[$k] }
        $el.Add($e)
    }
    $text = { param($t, $size, $container) @{ text = $t; originalText = $t; fontSize = $size; fontFamily = 5; textAlign = $(if ($container) { 'center' } else { 'left' }); verticalAlign = $(if ($container) { 'middle' } else { 'top' }); lineHeight = 1.25; autoResize = $true; containerId = $container } }
    $cells = [math]::Max(1, [math]::Ceiling($Count / 10)); $cols = [math]::Ceiling([math]::Sqrt($cells * 1.3)); $rows = [math]::Ceiling($cells / $cols)
    for ($c = 0; $c -lt $cells; $c++) {
        $ox = ($c % $cols) * 520; $oy = [math]::Floor($c / $cols) * 420; $bg = $colors[$c % 5]
        & $new "r$c" 'rectangle' $ox $oy 160 80 @{ backgroundColor = $bg; roundness = @{ type = 3 }; boundElements = @(@{ type = 'text'; id = "rt$c" }) }
        & $new "rt$c" 'text' ($ox + 30) ($oy + 28) 100 25 (& $text "服务 $c" 20 "r$c")
        & $new "s$c" 'rectangle' ($ox + 300) $oy 160 80 @{ boundElements = @(@{ type = 'text'; id = "st$c" }) }
        & $new "st$c" 'text' ($ox + 330) ($oy + 28) 100 25 (& $text "Step $c" 20 "s$c")
        & $new "a$c" 'arrow' ($ox + 160) ($oy + 40) 140 0 @{ points = @(@(0, 0), @(140, 0)); endArrowhead = 'arrow'; startArrowhead = $null; startBinding = @{ elementId = "r$c"; focus = 0; gap = 0; fixedPoint = @(1, 0.5) }; endBinding = @{ elementId = "s$c"; focus = 0; gap = 0; fixedPoint = @(0, 0.5) } }
        & $new "d$c" 'diamond' $ox ($oy + 130) 150 110 @{ backgroundColor = $colors[($c + 2) % 5]; fillStyle = 'cross-hatch' }
        & $new "e$c" 'ellipse' ($ox + 180) ($oy + 130) 130 100 @{ backgroundColor = $bg; fillStyle = 'solid' }
        & $new "n$c" 'rectangle' ($ox + 340) ($oy + 130) 140 140 @{ backgroundColor = '#ffec99'; fillStyle = 'solid'; customData = @{ logeaseSticky = $true }; boundElements = @(@{ type = 'text'; id = "nt$c" }) }
        & $new "nt$c" 'text' ($ox + 350) ($oy + 170) 120 50 (& $text "便签 $c`n待确认" 18 "n$c")
        & $new "t$c" 'text' $ox ($oy + 260) 300 50 (& $text "第 $c 组说明文字`nrendering notes for block $c" 18 $null)
        $pts = @(0..39 | ForEach-Object { , @([math]::Round($_ * 5.0, 1), [math]::Round(22 * [math]::Sin($_ / 3.0 + $c), 1)) })
        & $new "f$c" 'freedraw' $ox ($oy + 345) 195 44 @{ points = $pts; pressures = @(); simulatePressure = $true; strokeColor = '#e03131' }
        & $new "l$c" 'line' ($ox + 230) ($oy + 330) 220 50 @{ points = @(@(0, 0), @(110, 50), @(220, 0)); strokeStyle = 'dashed'; strokeColor = '#1971c2' }
    }
    $w = $cols * 520 - 60; $h = $rows * 420 - 40
    if ($Images -gt 0) {
        Add-Type -AssemblyName System.Drawing
        for ($i = 0; $i -lt $Images; $i++) {
            $bmp = [Drawing.Bitmap]::new(1600, 1000); $g = [Drawing.Graphics]::FromImage($bmp)
            for ($k = 0; $k -lt 400; $k++) {
                $b = [Drawing.SolidBrush]::new([Drawing.Color]::FromArgb(255, ($k * 37 + $i * 50) % 256, ($k * 91) % 256, ($k * 13 + $i * 20) % 256))
                $g.FillEllipse($b, ($k * 271) % 1500, ($k * 157 + $i * 40) % 950, 180, 180); $b.Dispose()
            }
            $ms = [IO.MemoryStream]::new(); $bmp.Save($ms, [Drawing.Imaging.ImageFormat]::Png); $g.Dispose(); $bmp.Dispose()
            $files["img$i"] = @{ id = "img$i"; mimeType = 'image/png'; dataURL = 'data:image/png;base64,' + [Convert]::ToBase64String($ms.ToArray()); created = 1 }
            & $new "p$i" 'image' (($i % 5) * 660) ($h + 40 + [math]::Floor($i / 5) * 420) 640 400 @{ fileId = "img$i"; status = 'saved'; scale = @(1, 1) }
        }
        $w = [math]::Max($w, 3280); $h += 40 + [math]::Ceiling($Images / 5) * 420
    }
    & $new 'drag-target' 'rectangle' ($w / 2 - 130) ($h / 2 - 90) 260 180 @{ backgroundColor = '#ff8787'; fillStyle = 'solid' }
    [ordered]@{ type = 'excalidraw'; version = 2; source = 'plume-bench'; elements = $el; appState = @{ viewBackgroundColor = '#ffffff' }; files = $files } | ConvertTo-Json -Depth 12 -Compress
}

function New-BoardFixture([string]$Dir, [int]$Count, [int]$Images = 0) {
    $sub = Join-Path $Dir 'board'; New-Item -ItemType Directory -Force $sub | Out-Null
    $p = Join-Path $sub "board-$Count-$Images.excalidraw"
    if (-not (Test-Path $p)) { [IO.File]::WriteAllText($p, (New-BoardScene $Count $Images), [Text.UTF8Encoding]::new($false)) }
    $p
}

# 文档里嵌 20 块白板，每块 30 个元素
function New-BoardDocFixture([string]$Dir) {
    $sub = Join-Path $Dir 'board-doc'; New-Item -ItemType Directory -Force $sub | Out-Null
    $p = Join-Path $sub 'doc-001.md'
    if (-not (Test-Path $p)) {
        $sb = [Text.StringBuilder]::new("# 白板文档`n`n")
        for ($i = 0; $i -lt 20; $i++) { [void]$sb.Append("## 第 $i 块`n`n这一节配一张白板图。`n`n``````excalidraw`n$(New-BoardScene 30 0 ($i + 1))`n```````n`n") }
        [IO.File]::WriteAllText($p, $sb.ToString(), [Text.UTF8Encoding]::new($false))
    }
    $p
}

# ---------------------------------------------------------------- 采样工具
function Get-GpuBytes([int]$ProcessId) {
    $d = 0.0; $s = 0.0
    try {
        $samples = (Get-Counter "\GPU Process Memory(pid_${ProcessId}_*)\Dedicated Usage", "\GPU Process Memory(pid_${ProcessId}_*)\Shared Usage" -ErrorAction Stop).CounterSamples
        foreach ($c in $samples) {
            if ($c.Path -like '*dedicated usage') { $d += $c.CookedValue } else { $s += $c.CookedValue }
        }
    } catch { }
    [pscustomobject]@{ Dedicated = $d; Shared = $s }
}

function Get-Children([int]$ProcessId) {
    @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$ProcessId" -ErrorAction SilentlyContinue)
}

function Get-SystemBusy100ns {
    $i = 0L; $k = 0L; $u = 0L
    [BenchWin]::GetSystemTimes([ref]$i, [ref]$k, [ref]$u) | Out-Null
    # kernel 时间包含 idle
    [double]($k + $u - $i)
}

function Get-ProcMs([Diagnostics.Process]$P) { ([DateTime]::UtcNow - $P.StartTime.ToUniversalTime()).TotalMilliseconds }

# 读日志里指定事件的行（应用一直在写，按共享方式打开；只解析要的事件，逐帧记录很多时也不拖慢）
function Read-Marks([string]$Log, [string[]]$Events) {
    if (-not (Test-Path $Log)) { return @() }
    $fs = [IO.FileStream]::new($Log, 'Open', 'Read', 'ReadWrite')
    try { $text = [IO.StreamReader]::new($fs).ReadToEnd() } finally { $fs.Dispose() }
    $pattern = '(?m)^([\d.]+) (' + (($Events | ForEach-Object { [regex]::Escape($_) }) -join '|') + ')(?: ([^\r\n]*))?\r?$'
    @([regex]::Matches($text, $pattern) | ForEach-Object {
        [pscustomobject]@{ Ms = [double]$_.Groups[1].Value; Event = $_.Groups[2].Value; Detail = $_.Groups[3].Value.Trim() }
    })
}

function MB([double]$b) { [math]::Round($b / 1MB, 1) }

function Get-Pct([double[]]$Values, [double]$P) {
    $v = @($Values | Sort-Object)
    if ($v.Count -eq 0) { return $null }
    $ix = [math]::Min($v.Count - 1, [math]::Max(0, [math]::Ceiling($P / 100 * $v.Count) - 1))
    [math]::Round($v[$ix], 2)
}

# 进程资源快照
function Get-Snapshot([Diagnostics.Process]$P) {
    $P.Refresh()
    $io = [BenchWin+IO_COUNTERS]::new()
    [BenchWin]::GetProcessIoCounters($P.Handle, [ref]$io) | Out-Null
    $cycles = 0UL; [BenchWin]::QueryProcessCycleTime($P.Handle, [ref]$cycles) | Out-Null
    [pscustomobject]@{
        CpuMs   = $P.TotalProcessorTime.TotalMilliseconds
        Cycles  = [double]$cycles
        PrivWs  = [double][BenchWin]::PrivateWs($P.Handle)
        Private = $P.PrivateMemorySize64
        Ws      = $P.WorkingSet64
        Threads = $P.Threads.Count
        Handles = $P.HandleCount
        Gdi     = [BenchWin]::GetGuiResources($P.Handle, 0)
        User    = [BenchWin]::GetGuiResources($P.Handle, 1)
        ReadB   = [double]$io.ReadBytes
        Wall    = [Diagnostics.Stopwatch]::GetTimestamp()
    }
}

# 一段时间窗口：CPU、唤醒、帧、系统其他负载；期间每秒采一次内存
function Measure-Window([Diagnostics.Process]$P, [string]$Log, [double]$Seconds, [scriptblock]$Action = $null) {
    $cs0 = [double][BenchWin]::ContextSwitches($P.Id)
    $sys0 = Get-SystemBusy100ns
    $s0 = Get-Snapshot $P
    $ms0 = Get-ProcMs $P
    $privSeries = [Collections.Generic.List[double]]::new()
    $wsSeries = [Collections.Generic.List[double]]::new()
    if ($Action) { & $Action }
    $end = [DateTime]::UtcNow.AddSeconds($Seconds)
    while ([DateTime]::UtcNow -lt $end) {
        Start-Sleep -Milliseconds 1000
        $P.Refresh(); $privSeries.Add($P.PrivateMemorySize64); $wsSeries.Add($P.WorkingSet64)
    }
    $s1 = Get-Snapshot $P
    $ms1 = Get-ProcMs $P
    $sys1 = Get-SystemBusy100ns
    $cs1 = [double][BenchWin]::ContextSwitches($P.Id)
    $wall = ($s1.Wall - $s0.Wall) / [Diagnostics.Stopwatch]::Frequency
    $cpu = $s1.CpuMs - $s0.CpuMs
    $frames = @(Read-Marks $Log 'frame' | Where-Object { $_.Ms -ge $ms0 -and $_.Ms -le $ms1 })
    $ambient = ((($sys1 - $sys0) / 10000.0) - $cpu) / ($wall * 1000 * $CpuCount) * 100
    [pscustomobject]@{
        Ms0 = $ms0; Ms1 = $ms1; Wall = $wall
        CpuPct     = [math]::Round($cpu / ($wall * 10), 2)
        # 同一段时间按时钟周期算的 CPU：不受 15.6 ms 计时粒度影响，空闲这种极低的占用只能看它
        CyclePct   = [math]::Round(($s1.Cycles - $s0.Cycles) / ($TscMHz * 1e6 * $wall) * 100, 3)
        CpuMs      = [math]::Round(($s1.Cycles - $s0.Cycles) / ($TscMHz * 1e3), 1)
        Wakeups    = [math]::Round(($cs1 - $cs0) / $wall, 1)
        Fps        = [math]::Round($frames.Count / $wall, 1)
        FrameCosts = @($frames | ForEach-Object { [double]$_.Detail })
        Ambient    = [math]::Round([math]::Max(0, $ambient), 1)
        End        = $s1
        MinWs      = if ($wsSeries.Count) { ($wsSeries | Measure-Object -Minimum).Minimum } else { $s1.Ws }
        PrivSeries = @($privSeries | ForEach-Object { MB $_ })
    }
}

# 投递一串输入，把每次投递时刻与应用记录的 input_paint 配对，得到「投递 → 结果画进帧」的延迟
function Get-InputLatencies([string]$Log, [double[]]$PostMs, [string]$Kind) {
    $marks = Read-Marks $Log 'input', 'input_paint' | Where-Object Detail -eq $Kind
    $paints = @($marks | Where-Object Event -eq 'input_paint' | ForEach-Object Ms)
    $inputs = @($marks | Where-Object Event -eq 'input' | ForEach-Object Ms)
    $e2e = @(); $app = @()
    foreach ($t in $PostMs) {
        $pt = $paints | Where-Object { $_ -ge $t } | Select-Object -First 1
        if ($null -ne $pt) { $e2e += ($pt - $t) }
        $it = $inputs | Where-Object { $_ -ge $t } | Select-Object -First 1
        if ($null -ne $it -and $null -ne $pt) { $app += ($pt - $it) }
    }
    [pscustomobject]@{ E2E = $e2e; App = $app }
}

# 从投递到结果画完：找投递之后才开始画的第一帧。不靠应用里的输入埋点，白板和旧版本也能用
function Get-FrameLatencies([string]$Log, [double[]]$PostMs) {
    $frames = @(Read-Marks $Log 'frame'); $j = 0; $out = @()
    foreach ($t in $PostMs) {
        while ($j -lt $frames.Count -and ($frames[$j].Ms - [double]$frames[$j].Detail) -lt $t) { $j++ }
        if ($j -lt $frames.Count) { $out += [math]::Round($frames[$j].Ms - $t, 1) }
    }
    $out
}

# 等 CPU 安静：连续 3 个 250 ms 窗口 CPU 占用都低于单核 2%。返回有没有等到
function Wait-Quiet([Diagnostics.Process]$P, [int]$Seconds = 120) {
    $quiet = 0; $deadline = [DateTime]::Now.AddSeconds($Seconds); $prev = $P.TotalProcessorTime.TotalMilliseconds
    while ($quiet -lt 3) {
        Start-Sleep -Milliseconds 250
        $P.Refresh(); $now = $P.TotalProcessorTime.TotalMilliseconds
        if (($now - $prev) -lt 5) { $quiet++ } else { $quiet = 0 }
        $prev = $now
        if ([DateTime]::Now -gt $deadline) { return $false }
    }
    $true
}

function Test-Building { @(Get-Process rustc, link, lld-link, 'rust-lld', cl -ErrorAction SilentlyContinue).Count -gt 0 }

# 每轮开始前等机器安静：没有编译任务，其他进程合计占用低于 25%，最多等 15 分钟
function Wait-Machine {
    $deadline = [DateTime]::Now.AddMinutes(15); $told = $false
    while ([DateTime]::Now -lt $deadline) {
        $b0 = Get-SystemBusy100ns; Start-Sleep -Milliseconds 1000
        $busy = ((Get-SystemBusy100ns) - $b0) / 1e7 / $CpuCount * 100
        $builds = @(Get-Process rustc, link, lld-link, 'rust-lld', cl -ErrorAction SilentlyContinue).Count
        if ($builds -eq 0 -and $busy -lt 25) { return }
        if (-not $told) { Write-Host ("  waiting for a quiet machine (builds={0}, load={1:N0}%)" -f $builds, $busy); $told = $true }
        Start-Sleep -Seconds 3
    }
}

function Save-Shot([IntPtr]$Hwnd, [string]$Name) {
    if (-not $Screenshots) { return }
    Add-Type -AssemblyName System.Drawing
    $r = [BenchWin+RECT]::new(); [BenchWin]::GetWindowRect($Hwnd, [ref]$r) | Out-Null
    $bmp = [Drawing.Bitmap]::new([math]::Max(1, $r.Right - $r.Left), [math]::Max(1, $r.Bottom - $r.Top))
    $g = [Drawing.Graphics]::FromImage($bmp); $dc = $g.GetHdc()
    [BenchWin]::PrintWindow($Hwnd, $dc, 2) | Out-Null
    $g.ReleaseHdc($dc); $g.Dispose()
    $bmp.Save((Join-Path $OutDir "shot-$Name.png")); $bmp.Dispose()
}

# 带修饰键的一次按键，返回投递时刻；应用处理消息时才看修饰键，所以按住一会儿再放开
function Send-Chord([Diagnostics.Process]$P, [IntPtr]$Hwnd, [int]$Vk, [switch]$Ctrl, [switch]$Shift) {
    if (-not [BenchWin]::Modifiers($Hwnd, $Ctrl, $Shift)) { throw 'cannot set modifier keys' }
    Start-Sleep -Milliseconds 20
    Get-ProcMs $P
    [BenchWin]::Key($Hwnd, $Vk)
    Start-Sleep -Milliseconds 60
    [BenchWin]::Modifiers($Hwnd, $false, $false) | Out-Null
}

# 按住左键从 (x, y) 拖出一段弧线，返回每次移动的投递时刻
function Send-Drag([Diagnostics.Process]$P, [IntPtr]$Hwnd, [int]$X, [int]$Y, [int]$Moves, [int]$Reach) {
    [BenchWin]::Mouse($Hwnd, 0x0200, 0, $X, $Y); Start-Sleep -Milliseconds 60
    [BenchWin]::Mouse($Hwnd, 0x0201, 1, $X, $Y); Start-Sleep -Milliseconds 30
    for ($i = 1; $i -le $Moves; $i++) {
        $a = $i / $Moves * [math]::PI
        Get-ProcMs $P
        [BenchWin]::Mouse($Hwnd, 0x0200, 1, $X + [int]($Reach * [math]::Sin($a)), $Y + [int]($Reach * (1 - [math]::Cos($a)) / 2))
        Start-Sleep -Milliseconds 16
    }
    [BenchWin]::Mouse($Hwnd, 0x0202, 0, $X + [int]($Reach * [math]::Sin([math]::PI)), $Y + $Reach)
}

# ---------------------------------------------------------------- 单轮
function Invoke-Run([string]$ExePath, [hashtable]$Sc, [string]$Work, [string]$Tag, [bool]$LoadOnly) {
    $Files = @($Sc.Files)
    $Steps = @($Sc.Steps)
    $profile = Join-Path $Work ('profile-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Force $profile | Out-Null
    $log = Join-Path $profile 'bench.log'
    $data = Join-Path $profile 'Plume'
    New-Item -ItemType Directory -Force $data | Out-Null
    # 会改动文件的场景用副本，不弄脏测试文档
    if ($Sc.Copy) {
        $docs = Join-Path $profile 'docs'; New-Item -ItemType Directory -Force $docs | Out-Null
        $Files = @($Files | ForEach-Object { Copy-Item $_ $docs -PassThru | ForEach-Object FullName })
    }
    if ($Sc.Prefs) {
        $prefs = $Sc.Prefs.Clone()
        if ($Sc.Copy) { $prefs.workspaces = @($docs) }
        $prefs | ConvertTo-Json -Depth 4 -Compress | Set-Content -Encoding utf8NoBOM (Join-Path $data 'settings.json')
    }
    if ($Sc.Board) {
        New-Item -ItemType Directory -Force (Join-Path $data 'whiteboard') | Out-Null
        Copy-Item $Sc.Board (Join-Path $data 'whiteboard\scratch.excalidraw')
    }

    $psi = [Diagnostics.ProcessStartInfo]::new($ExePath)
    $psi.UseShellExecute = $false
    foreach ($f in $Files) { $psi.ArgumentList.Add($f) }
    # 单实例管道的名字取自 USERNAME：带上本进程号，不会和别的测试或正在用的 Plume 连到一起
    $psi.Environment['USERNAME'] = "plumebench$PID"
    $psi.Environment['APPDATA'] = $profile
    $psi.Environment['LOCALAPPDATA'] = $profile
    $psi.Environment['PLUME_BENCH_LOG'] = $log
    $p = [Diagnostics.Process]::Start($psi)
    $procId = $p.Id
    $result = [ordered]@{}
    try {
        # ---- 1) 加载：等首帧与所有文档就绪
        $deadline = [DateTime]::Now.AddSeconds(120)
        $hwnd = [IntPtr]::Zero; $windowMs = $null
        while ($true) {
            if ($p.HasExited) { throw "Plume exited early (code $($p.ExitCode))" }
            if ($hwnd -eq [IntPtr]::Zero) {
                $hwnd = [BenchWin]::FindMainWindow($procId)
                if ($hwnd -ne [IntPtr]::Zero) { $windowMs = Get-ProcMs $p }
            }
            $marks = Read-Marks $log 'first_frame', 'doc_ready'
            $first = $marks | Where-Object Event -eq 'first_frame' | Select-Object -First 1
            $docs = @($marks | Where-Object Event -eq 'doc_ready')
            $need = if ($first -and $first.Detail -eq 'with_doc') { $Files.Count - 1 } else { $Files.Count }
            if ($first -and $docs.Count -ge $need -and $hwnd -ne [IntPtr]::Zero) { break }
            if ([DateTime]::Now -gt $deadline) { throw 'timeout waiting for documents' }
            Start-Sleep -Milliseconds 25
        }
        $readyMs = if ($need -gt 0) { ($docs | Measure-Object Ms -Maximum).Maximum } else { $first.Ms }

        $timedOut = -not (Wait-Quiet $p)
        $settled = Get-Snapshot $p
        $result.WindowMs = [math]::Round($windowMs)
        $result.FirstFrameMs = $first.Ms
        $result.ReadyMs = $readyMs
        $result.SettledMs = [math]::Round((Get-ProcMs $p) - $(if ($timedOut) { 0 } else { 750 }))
        $result.SettleTimedOut = $timedOut
        $result.LoadCpuMs = [math]::Round($settled.CpuMs)
        $result.IoReadMB = MB $settled.ReadB
        if ($LoadOnly) { return [pscustomobject]$result }

        # ---- 2) 前台空闲
        $w = Measure-Window $p $log $IdleSeconds
        $gpu = Get-GpuBytes $procId
        $kids = Get-Children $procId
        $result.IdleCpuPct = $w.CpuPct
        $result.IdleCyclePct = $w.CyclePct
        $result.PrivateWsMB = MB $w.End.PrivWs
        $result.IdleWakeups = $w.Wakeups
        $result.IdleFps = $w.Fps
        $result.AmbientPct = $w.Ambient
        $result.PrivateMB = MB $w.End.Private
        $result.WorkingSetMB = MB $w.End.Ws
        $result.MinWsMB = MB $w.MinWs
        $result.PrivSeries = $w.PrivSeries
        $result.GpuDedMB = MB $gpu.Dedicated
        $result.GpuShrMB = MB $gpu.Shared
        $result.Threads = $w.End.Threads
        $result.Handles = $w.End.Handles
        $result.GdiObjects = $w.End.Gdi
        $result.UserObjects = $w.End.User
        $result.Children = $kids.Count
        $result.ChildPrivMB = MB (($kids | ForEach-Object { (Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue).PrivateMemorySize64 } | Measure-Object -Sum).Sum)

        $dpi = [BenchWin]::GetDpiForWindow($hwnd) / 96.0
        $rc = [BenchWin+RECT]::new(); [BenchWin]::GetClientRect($hwnd, [ref]$rc) | Out-Null
        $cw = $rc.Right
        Save-Shot $hwnd "$Tag-idle"

        # ---- 3) 打字（单文件）：点到 H1 行尾，按固定间隔投递字符
        if ('type' -in $Steps) {
            [BenchWin]::Click($hwnd, [int](880 * $dpi), [int](222 * $dpi))
            Start-Sleep -Milliseconds 800
            $posts = [Collections.Generic.List[double]]::new()
            $priv0 = (Get-Snapshot $p).Private
            $tw = Measure-Window $p $log 0 {
                for ($i = 0; $i -lt $TypeChars; $i++) {
                    $posts.Add((Get-ProcMs $p))
                    [BenchWin]::Char($hwnd, [char](97 + $i % 26))
                    Start-Sleep -Milliseconds $TypeIntervalMs
                }
                Start-Sleep -Milliseconds 500
            }
            $lat = Get-InputLatencies $log $posts.ToArray() 'type'
            $result.TypeCpuPct = $tw.CpuPct
            $result.TypeCpuMsPerKey = [math]::Round($tw.CpuMs / $TypeChars, 2)
            $result.TypeFrameP95 = Get-Pct $tw.FrameCosts 95
            $result.TypeLat = $lat.E2E
            $result.TypeAppLat = $lat.App
            $result.TypeLatP50 = Get-Pct $lat.E2E 50
            $result.TypeLatP95 = Get-Pct $lat.E2E 95
            $result.TypeLatMax = Get-Pct $lat.E2E 100
            $result.TypeMissed = $TypeChars - $lat.E2E.Count
            $result.TypePrivDeltaMB = MB ($tw.End.Private - $priv0)
            Save-Shot $hwnd "$Tag-type"
        }

        # ---- 4) 滚动：每 20 ms 一格向下，统计滚动期间及随后 1 秒
        if ('scroll' -in $Steps) {
            $sw = Measure-Window $p $log 0 {
                for ($i = 0; $i -lt $ScrollTicks; $i++) { [BenchWin]::Wheel($hwnd, -120); Start-Sleep -Milliseconds 20 }
                Start-Sleep -Seconds 1
            }
            $result.ScrollCpuPct = [math]::Round($sw.CpuPct, 1)
            $result.ScrollCpuMsPerTick = [math]::Round($sw.CpuMs / $ScrollTicks, 2)
            $result.ScrollFps = $sw.Fps
            $result.ScrollFrames = $sw.FrameCosts
            $result.ScrollFrameP50 = Get-Pct $sw.FrameCosts 50
            $result.ScrollFrameP95 = Get-Pct $sw.FrameCosts 95
            $result.ScrollFrameP99 = Get-Pct $sw.FrameCosts 99
            $result.ScrollSlowPct = if ($sw.FrameCosts.Count) { [math]::Round(@($sw.FrameCosts | Where-Object { $_ -gt 16.7 }).Count / $sw.FrameCosts.Count * 100, 1) } else { $null }
            $result.ScrollPrivMB = MB $sw.End.Private
        }

        # ---- 5) 切换标签（多文件）：在最右两个可见标签之间来回点
        if ('tabs' -in $Steps) {
            $xA = $cw - [int](262 * $dpi); $xB = $cw - [int](133 * $dpi); $ty = [int](55 * $dpi)
            $posts = [Collections.Generic.List[double]]::new()
            $tw = Measure-Window $p $log 0 {
                for ($i = 0; $i -lt $TabSwitches; $i++) {
                    $posts.Add((Get-ProcMs $p))
                    [BenchWin]::Click($hwnd, $(if ($i % 2) { $xB } else { $xA }), $ty)
                    Start-Sleep -Milliseconds 400
                }
            }
            $lat = Get-InputLatencies $log $posts.ToArray() 'tab'
            $result.TabLat = $lat.E2E
            $result.TabLatP50 = Get-Pct $lat.E2E 50
            $result.TabLatP95 = Get-Pct $lat.E2E 95
            $result.TabLatMax = Get-Pct $lat.E2E 100
            $result.TabMissed = $TabSwitches - $lat.E2E.Count
            $result.TabCpuPct = $tw.CpuPct
            $result.TabFps = $tw.Fps
            $result.TabFrameMs = [math]::Round(($tw.FrameCosts | Measure-Object -Sum).Sum / $TabSwitches, 1)   # 每次切换里画帧共花多少毫秒
            $result.TabCpuMsPerSwitch = [math]::Round($tw.CpuMs / $TabSwitches, 1)
            $result.TabPrivMB = MB $tw.End.Private
        }

        # ---- 6) 最小化：先等 3 秒让最小化后的收缩完成，再统计
        if ('minimize' -in $Steps) {
            [BenchWin]::SysCommand($hwnd, 0xF020)
            Start-Sleep -Seconds 3
            $mw = Measure-Window $p $log $MinimizedSeconds
            $g = Get-GpuBytes $procId
            $result.MinCpuPct = $mw.CpuPct
            $result.MinCyclePct = $mw.CyclePct
            $result.MinWakeups = $mw.Wakeups
            $result.MinFps = $mw.Fps
            $result.MinPrivMB = MB $mw.End.Private
            $result.MinPrivWsMB = MB $mw.End.PrivWs
            $result.MinimizedWsMB = MB $mw.End.Ws
            $result.MinGpuDedMB = MB $g.Dedicated
            [BenchWin]::SysCommand($hwnd, 0xF120)
            Start-Sleep -Seconds 2
        }

        # ---- 7) 关闭全部标签（多文件）：中键逐个关掉最左边的标签，回到主页静置后看内存回落了多少
        if ('close' -in $Steps) {
            for ($i = 0; $i -lt $Files.Count + 2; $i++) {
                [BenchWin]::MiddleClick($hwnd, [int](384 * $dpi), [int](55 * $dpi))
                Start-Sleep -Milliseconds 500
            }
            $cw2 = Measure-Window $p $log 15
            $g2 = Get-GpuBytes $procId
            $result.ClosedPrivMB = MB $cw2.End.Private
            $result.ClosedWsMB = MB $cw2.End.Ws
            $result.ClosedGpuShrMB = MB $g2.Shared
            $result.ClosedGpuDedMB = MB $g2.Dedicated
            $result.ClosedHandles = $cw2.End.Handles
            $result.ClosedGdi = $cw2.End.Gdi
            Save-Shot $hwnd "$Tag-closed"
        }

        # ---- 8) 白板
        if ($Sc.Board) {
            # 先点一下主页下方的空白处：旧版本启动后主页没有键盘焦点，快捷键不响应
            [BenchWin]::Click($hwnd, [int]($rc.Right * 0.6), [int]($rc.Bottom * 0.85))
            Start-Sleep -Milliseconds 500
        }
        if ('board' -in $Steps) {
            # 画布上边是标题栏、下边只有边距，中心比窗口中心低一点。缩放要以画布中心为准，红色矩形才一直在正中
            $low = [int](10.4 * $dpi)
            $cx = [int]($rc.Right / 2); $cy = [int]($rc.Bottom / 2) + $low
            $before = Get-Snapshot $p
            if ($Screenshots) { [IO.File]::AppendAllText((Join-Path $OutDir 'open-post.txt'), "$Tag $(Get-ProcMs $p)`n") }
            $post = Send-Chord $p $hwnd 0x42 -Ctrl -Shift
            if (-not (Wait-Quiet $p 60)) { $result.BoardOpenTimedOut = 1 }
            $opened = Get-Snapshot $p
            # 按键瞬间有一帧空刷新，白板第一次画出来的是随后最重的那一帧；打开耗时 = 载入文件 + 这一帧
            $heavy = Read-Marks $log 'frame' | Where-Object { $_.Ms -ge $post -and $_.Ms -le $post + 3000 } | Sort-Object { [double]$_.Detail } | Select-Object -Last 1
            $result.BoardOpenMs = [math]::Round($heavy.Ms - $post, 1)
            $result.BoardFirstPaintMs = [double]$heavy.Detail
            $result.BoardOpenCpuMs = [math]::Round(($opened.Cycles - $before.Cycles) / ($TscMHz * 1e3))
            $bw = Measure-Window $p $log 10; $g = Get-GpuBytes $procId
            $result.BoardIdleCyclePct = $bw.CyclePct
            $result.BoardIdleWakeups = $bw.Wakeups
            $result.BoardIdleFps = $bw.Fps
            $result.BoardPrivMB = MB $bw.End.Private
            $result.BoardPrivWsMB = MB $bw.End.PrivWs
            $result.BoardGpuDedMB = MB $g.Dedicated
            Save-Shot $hwnd "$Tag-board-fit"

            # 一段白板操作：统计 CPU、帧率、帧耗时、从投递到画完的延迟
            $phase = {
                param($Name, [scriptblock]$Act)
                $posts = [Collections.Generic.List[double]]::new()
                $m = Measure-Window $p $log 0 { foreach ($t in (& $Act)) { $posts.Add($t) }; Start-Sleep -Milliseconds 500 }
                $lat = @(Get-FrameLatencies $log $posts.ToArray())
                $result["Board${Name}CpuPct"] = $m.CyclePct
                $result["Board${Name}CpuMs"] = $m.CpuMs
                $result["Board${Name}Fps"] = $m.Fps
                $result["Board${Name}FrameP50"] = Get-Pct $m.FrameCosts 50
                $result["Board${Name}FrameP95"] = Get-Pct $m.FrameCosts 95
                $result["Board${Name}LatP50"] = Get-Pct $lat 50
                $result["Board${Name}LatP95"] = Get-Pct $lat 95
                $result["Board${Name}PrivMB"] = MB $m.End.Private
                Save-Shot $hwnd "$Tag-board-$Name"
                Wait-Quiet $p 20 | Out-Null
                # 最后一次输入到最后一帧：移动时先挪动、拉伸手头的画面，这是多久以后画面完全补齐、变清楚
                $last = if ($script:BoardLastInput) { $script:BoardLastInput } else { $posts[$posts.Count - 1] }
                $script:BoardLastInput = 0
                $end = Read-Marks $log 'frame' | Select-Object -Last 1
                $result["Board${Name}SettleMs"] = [math]::Round($end.Ms - $last)
            }
            $pan = { foreach ($d in -120, 120) { for ($i = 0; $i -lt 40; $i++) { Get-ProcMs $p; [BenchWin]::Wheel($hwnd, $d, $low); Start-Sleep -Milliseconds 20 } } }
            & $phase 'Pan' $pan
            # Ctrl+滚轮：放大 6 格再缩小 6 格，来回 4 次；最后放大 5 格停在接近 100% 的地方
            & $phase 'Zoom' {
                [BenchWin]::Modifiers($hwnd, $true, $false) | Out-Null; Start-Sleep -Milliseconds 30
                for ($r = 0; $r -lt 4; $r++) { foreach ($d in 120, -120) { for ($i = 0; $i -lt 6; $i++) { Get-ProcMs $p; [BenchWin]::Wheel($hwnd, $d, $low); Start-Sleep -Milliseconds 40 } } }
                for ($i = 0; $i -lt 5; $i++) { $script:BoardLastInput = Get-ProcMs $p; [BenchWin]::Wheel($hwnd, 120, $low); Start-Sleep -Milliseconds 40 }
                Start-Sleep -Milliseconds 300
                [BenchWin]::Modifiers($hwnd, $false, $false) | Out-Null
            }
            & $phase 'NearPan' $pan
            & $phase 'Drag' { Send-Drag $p $hwnd $cx $cy 90 ([int](220 * $dpi)) }
            [BenchWin]::Key($hwnd, 0x50); Start-Sleep -Milliseconds 100   # P：画笔
            & $phase 'Draw' { for ($k = 0; $k -lt 3; $k++) { Send-Drag $p $hwnd ($cx - [int](300 * $dpi)) ($cy - [int]((150 - 80 * $k) * $dpi)) 40 ([int](180 * $dpi)) } }
            # 激光笔画一笔后松手：只剩轨迹自己淡出，没有任何输入，这时的帧率就是动画能不能跟满屏幕刷新
            [BenchWin]::Key($hwnd, 0x4B); Start-Sleep -Milliseconds 100   # K：激光笔
            Send-Drag $p $hwnd ($cx - [int](300 * $dpi)) $cy 40 ([int](180 * $dpi)) | Out-Null
            $lm = Measure-Window $p $log 0 { Start-Sleep -Milliseconds 900 }
            $result.BoardLaserFps = $lm.Fps
            $result.BoardLaserCpuPct = $lm.CyclePct
            $result.BoardLaserFrameP50 = Get-Pct $lm.FrameCosts 50
            $result.BoardLaserFrameP95 = Get-Pct $lm.FrameCosts 95
            Wait-Quiet $p 20 | Out-Null

            $p.Refresh()
            $result.BoardPeakPrivMB = MB $p.PeakPagedMemorySize64
            # Esc：先收起工具和选中，再按一次保存并关闭
            $c0 = Get-Snapshot $p
            for ($i = 0; $i -lt 4; $i++) { [BenchWin]::Key($hwnd, 0x1B); Start-Sleep -Milliseconds 250 }
            Wait-Quiet $p 30 | Out-Null
            $result.BoardCloseCpuMs = [math]::Round(((Get-Snapshot $p).Cycles - $c0.Cycles) / ($TscMHz * 1e3))
            $bc = Measure-Window $p $log 8; $g = Get-GpuBytes $procId
            $result.BoardClosedPrivMB = MB $bc.End.Private
            $result.BoardClosedPrivWsMB = MB $bc.End.PrivWs
            $result.BoardClosedGpuDedMB = MB $g.Dedicated
            # 草稿文件里多出来的 3 笔手绘说明操作都落到了画布上
            $saved = Get-Content -Raw (Join-Path $data 'whiteboard\scratch.excalidraw') | ConvertFrom-Json
            $original = Get-Content -Raw $Sc.Board | ConvertFrom-Json
            $result.BoardDrawn = $saved.elements.Count - $original.elements.Count
            $result.BoardDragged = [math]::Round([math]::Abs((@($saved.elements | Where-Object id -eq 'drag-target')[0].y) - (@($original.elements | Where-Object id -eq 'drag-target')[0].y)))
            Save-Shot $hwnd "$Tag-board-closed"
            # 同一块白板每轮放大到的倍数一样，红块在画布上移动的距离也就一样；对不上说明有按键或滚轮没送到。
            # 参考值取第一轮的结果：要是每一轮都报对不上，先怀疑第一轮
            if (-not $script:DragExpected) { $script:DragExpected = @{} }
            if (-not $script:DragExpected.ContainsKey($Sc.Board) -and $result.BoardDragged -ge 1) { $script:DragExpected[$Sc.Board] = $result.BoardDragged }
            if ($result.BoardDrawn -ne 3 -or [math]::Abs($result.BoardDragged - $script:DragExpected[$Sc.Board]) -gt 2 -or $result.BoardDragged -lt 1) {
                Write-Host "  WARNING: board input went missing (drawn=$($result.BoardDrawn) dragged=$($result.BoardDragged) expected=$($script:DragExpected[$Sc.Board]))"
                $result.BoardInputMissed = 1
            }
        }

        # ---- 9) 反复操作：每一圈记一次内存与句柄，看有没有越用越多
        if ('cycles' -in $Steps) {
            $priv = @(); $gpuS = @(); $gdi = @(); $handles = @(); $frameMax = @()
            for ($k = 0; $k -lt 8; $k++) {
                if ($Sc.Board) {
                    # 旧版本关掉白板后主页会丢键盘焦点，每一圈都先点一下空白处
                    [BenchWin]::Click($hwnd, [int]($rc.Right * 0.6), [int]($rc.Bottom * 0.85)); Start-Sleep -Milliseconds 400
                    $post = Send-Chord $p $hwnd 0x42 -Ctrl -Shift; Wait-Quiet $p 30 | Out-Null
                    $heavy = Read-Marks $log 'frame' | Where-Object { $_.Ms -ge $post -and $_.Ms -le $post + 3000 } | ForEach-Object { [double]$_.Detail } | Measure-Object -Maximum
                    $frameMax += [math]::Round([double]$heavy.Maximum, 1)
                    for ($i = 0; $i -lt 10; $i++) { [BenchWin]::Wheel($hwnd, $(if ($i % 2) { 120 } else { -120 })); Start-Sleep -Milliseconds 30 }
                    [BenchWin]::Key($hwnd, 0x1B)
                } else {
                    for ($i = 0; $i -lt 40; $i++) { [BenchWin]::Wheel($hwnd, $(if ($i -lt 20) { -120 } else { 120 })); Start-Sleep -Milliseconds 20 }
                    $xA = $cw - [int](262 * $dpi); $xB = $cw - [int](133 * $dpi)
                    for ($i = 0; $i -lt 6; $i++) { [BenchWin]::Click($hwnd, $(if ($i % 2) { $xB } else { $xA }), [int](55 * $dpi)); Start-Sleep -Milliseconds 250 }
                    [BenchWin]::SysCommand($hwnd, 0xF020); Start-Sleep -Seconds 2
                    [BenchWin]::SysCommand($hwnd, 0xF120); Start-Sleep -Seconds 1
                }
                Start-Sleep -Seconds 3; Wait-Quiet $p 15 | Out-Null
                $s = Get-Snapshot $p; $g = Get-GpuBytes $procId
                $priv += MB $s.Private; $gpuS += MB ($g.Dedicated + $g.Shared); $gdi += $s.Gdi; $handles += $s.Handles
            }
            if ($Sc.Board) { $result.CycleOpenFrameMs = $frameMax }  # 每圈打开白板时最重的一帧；明显偏小说明那一圈没打开
            $result.CyclePriv = $priv; $result.CycleGpu = $gpuS; $result.CycleGdi = $gdi; $result.CycleHandles = $handles
            # 第 2 圈到最后一圈平均每圈涨多少；第 1 圈含首次建缓存，不算
            $result.CycleGrowthMB = [math]::Round(($priv[-1] - $priv[1]) / ($priv.Count - 2), 2)
            $result.CycleGdiGrowth = $gdi[-1] - $gdi[1]
            $result.CycleHandleGrowth = $handles[-1] - $handles[1]
        }

        # ---- 10) 反复「输入几个字再保存」
        if ('save' -in $Steps) {
            [BenchWin]::Click($hwnd, [int](880 * $dpi), [int](222 * $dpi)); Start-Sleep -Milliseconds 800
            $s0 = Get-Snapshot $p; $n = 30
            $m = Measure-Window $p $log 0 {
                for ($i = 0; $i -lt $n; $i++) {
                    for ($k = 0; $k -lt 3; $k++) { [BenchWin]::Char($hwnd, [char](97 + ($i + $k) % 26)); Start-Sleep -Milliseconds 30 }
                    Send-Chord $p $hwnd 0x53 -Ctrl | Out-Null
                    Start-Sleep -Milliseconds 250
                }
                Start-Sleep -Seconds 1
            }
            Wait-Quiet $p 30 | Out-Null; Start-Sleep -Seconds 3
            $s1 = Get-Snapshot $p
            $result.SaveCpuMsEach = [math]::Round(($s1.Cycles - $s0.Cycles) / ($TscMHz * 1e3) / $n, 1)
            $result.SaveFrameP95 = Get-Pct $m.FrameCosts 95
            $result.SaveFrameMax = Get-Pct $m.FrameCosts 100
            $result.SavePrivDeltaMB = MB ($s1.Private - $s0.Private)
            $history = @(Get-ChildItem (Join-Path $data 'history') -Recurse -File -ErrorAction SilentlyContinue)
            $result.HistoryVersions = @($history | Where-Object { $_.Name -match '^\d+-[0-9a-f]{32}-\d+$' }).Count
            $result.HistoryDiskMB = MB ($history | Measure-Object Length -Sum).Sum
            $result.SaveFileGrowth = (Get-Item $Files[0]).Length - (Get-Item $Sc.Files[0]).Length
            Save-Shot $hwnd "$Tag-save"
        }

        # ---- 11) AI 工具：起一个桥接进程，像 MCP 客户端那样读、搜、改文档
        if ('mcp' -in $Steps) {
            $bi = [Diagnostics.ProcessStartInfo]::new($ExePath, 'mcp')
            $bi.UseShellExecute = $false; $bi.CreateNoWindow = $true; $bi.RedirectStandardInput = $true; $bi.RedirectStandardOutput = $true
            $bi.StandardOutputEncoding = [Text.UTF8Encoding]::new($false); $bi.StandardInputEncoding = [Text.UTF8Encoding]::new($false)
            foreach ($k in 'USERNAME', 'APPDATA', 'LOCALAPPDATA') { $bi.Environment[$k] = $psi.Environment[$k] }
            $bridge = [Diagnostics.Process]::Start($bi)
            try {
                $script:rpcId = 0
                $rpc = {
                    param($Method, $Params)
                    $script:rpcId++
                    $bridge.StandardInput.WriteLine((@{ jsonrpc = '2.0'; id = $script:rpcId; method = $Method; params = $Params } | ConvertTo-Json -Depth 8 -Compress)); $bridge.StandardInput.Flush()
                    $task = $bridge.StandardOutput.ReadLineAsync()
                    if (-not $task.Wait(20000)) { throw "mcp $Method timed out" }
                    $task.Result | ConvertFrom-Json
                }
                & $rpc 'initialize' @{ protocolVersion = '2025-06-18'; capabilities = @{}; clientInfo = @{ name = 'plume-bench'; version = '1' } } | Out-Null
                $bridge.StandardInput.WriteLine('{"jsonrpc":"2.0","method":"notifications/initialized"}'); $bridge.StandardInput.Flush()
                $ctx = & $rpc 'tools/call' @{ name = 'get_context'; arguments = @{} }
                $result.McpLive = [int](($ctx.result | ConvertTo-Json -Depth 8 -Compress) -match 'live')
                $b0 = Get-Snapshot $bridge
                $bi0 = Measure-Window $bridge $log 8
                $result.McpBridgeIdleCyclePct = $bi0.CyclePct
                $result.McpBridgeWakeups = $bi0.Wakeups
                $result.McpBridgePrivMB = MB $bi0.End.Private
                $result.McpBridgePrivWsMB = MB $bi0.End.PrivWs
                foreach ($call in @(
                        @{ Key = 'Read'; N = 50; Name = 'read_doc'; Args = { param($i) @{ path = $Files[0]; view = 'blocks' } } },
                        @{ Key = 'Search'; N = 20; Name = 'search'; Args = { param($i) @{ query = '虚拟化排版' } } },
                        @{ Key = 'Edit'; N = 50; Name = 'append_doc'; Args = { param($i) @{ path = $Files[0]; markdown = "追加的第 $i 段。" } } })) {
                    $a0 = Get-Snapshot $p; $c0 = Get-Snapshot $bridge; $times = @(); $errors = 0
                    $series = @(MB $a0.Private)
                    for ($i = 0; $i -lt $call.N; $i++) {
                        $sw1 = [Diagnostics.Stopwatch]::StartNew()
                        $reply = & $rpc 'tools/call' @{ name = $call.Name; arguments = (& $call.Args $i) }
                        $times += $sw1.Elapsed.TotalMilliseconds
                        if ($i % 10 -eq 9) { $p.Refresh(); $series += MB $p.PrivateMemorySize64 }
                        if ($reply.error -or $reply.result.isError) { $errors++; if ($errors -eq 1) { Write-Host "    mcp $($call.Name): $($reply | ConvertTo-Json -Depth 6 -Compress)" } }
                    }
                    Wait-Quiet $p 20 | Out-Null
                    $a1 = Get-Snapshot $p; $c1 = Get-Snapshot $bridge
                    $result["Mcp$($call.Key)MsP50"] = Get-Pct $times 50
                    $result["Mcp$($call.Key)MsP95"] = Get-Pct $times 95
                    $result["Mcp$($call.Key)AppCpuMs"] = [math]::Round(($a1.Cycles - $a0.Cycles) / ($TscMHz * 1e3) / $call.N, 2)
                    $result["Mcp$($call.Key)BridgeCpuMs"] = [math]::Round(($c1.Cycles - $c0.Cycles) / ($TscMHz * 1e3) / $call.N, 2)
                    $result["Mcp$($call.Key)Errors"] = $errors
                    # 每 10 次调用记一次窗口进程的内存，看是不是随次数一直涨
                    $result["Mcp$($call.Key)PrivSeries"] = $series
                }
                $aEnd = Measure-Window $p $log 5
                $result.McpAppPrivMB = MB $aEnd.End.Private
                $result.McpBridgeEndPrivMB = MB (Get-Snapshot $bridge).Private
                Save-Shot $hwnd "$Tag-mcp"
            } finally { if (-not $bridge.HasExited) { $bridge.Kill() } }
        }

        $p.Refresh()
        $result.PeakPrivMB = MB $p.PeakPagedMemorySize64
        $result.PeakWsMB = MB $p.PeakWorkingSet64
        [pscustomobject]$result
    }
    finally {
        Get-Children $procId | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
        if ($Screenshots -and (Test-Path $log)) { Copy-Item $log (Join-Path $OutDir "log-$Tag.txt") -ErrorAction SilentlyContinue }
        if (-not $p.HasExited) { Stop-Process -Id $procId -Force -ErrorAction SilentlyContinue; $p.WaitForExit(5000) | Out-Null }
        Remove-Item -Recurse -Force $profile -ErrorAction SilentlyContinue
    }
}

# 原始样本数组（逐次延迟、逐帧耗时、每秒内存）不做中位数，只汇总分位数
$RawKeys = @('PrivSeries', 'CycleOpenFrameMs', 'TypeLat', 'TypeAppLat', 'ScrollFrames', 'TabLat', 'CyclePriv', 'CycleGpu', 'CycleGdi', 'CycleHandles', 'McpReadPrivSeries', 'McpSearchPrivSeries', 'McpEditPrivSeries')

function Get-Stat([object[]]$Rows, [string]$Name) {
    $v = @($Rows | ForEach-Object { $_.$Name } | Where-Object { $_ -ne $null -and $_ -isnot [bool] } | Sort-Object)
    if ($v.Count -eq 0) { return $null }
    $mid = if ($v.Count % 2) { $v[[int][math]::Floor($v.Count / 2)] } else { ($v[$v.Count / 2 - 1] + $v[$v.Count / 2]) / 2 }
    [pscustomobject]@{ Median = [math]::Round($mid, 2); Min = $v[0]; Max = $v[-1] }
}

function Get-Pooled([object[]]$Rows, [string]$Name) {
    $all = [double[]]@($Rows | ForEach-Object { $_.$Name } | Where-Object { $_ -ne $null })
    if ($all.Count -eq 0) { return $null }
    [pscustomobject]@{ N = $all.Count; P50 = Get-Pct $all 50; P95 = Get-Pct $all 95; P99 = Get-Pct $all 99; Max = Get-Pct $all 100 }
}

# ---------------------------------------------------------------- 场景
New-Item -ItemType Directory -Force $OutDir | Out-Null
$fixtures = if ($FixtureDir) { $FixtureDir } else { Join-Path $OutDir 'fixtures' }
$single = 'type', 'scroll', 'minimize'
$multi = 'scroll', 'tabs', 'minimize', 'close'
$scenarios = [ordered]@{
    'baseline'     = @{ Label = '空启动（无文档）'; Files = { @() }; Steps = @('minimize') }
    'single-small' = @{ Label = '单文件 · 小（10 KB）'; Files = { New-Fixtures $fixtures 'small' 1 10KB }; Steps = $single }
    'single-large' = @{ Label = '单文件 · 大（1 MB）'; Files = { New-Fixtures $fixtures 'large' 1 1MB }; Steps = $single }
    'single-huge'  = @{ Label = '单文件 · 超大（5 MB）'; Files = { New-Fixtures $fixtures 'huge' 1 5MB }; Steps = $single }
    'single-media' = @{ Label = '单文件 · 富内容（30 图表 / 公式 / 15 图片）'; Files = { New-MediaFixture $fixtures }; Steps = $single }
    'multi-small'  = @{ Label = '多文件 · 小（20 × 10 KB）'; Files = { New-Fixtures $fixtures 'small' 20 10KB }; Steps = $multi }
    'multi-large'  = @{ Label = '多文件 · 大（10 × 1 MB）'; Files = { New-Fixtures $fixtures 'large' 10 1MB }; Steps = $multi }

    'board-100'    = @{ Label = '白板 · 100 个元素'; Files = { @() }; Board = { New-BoardFixture $fixtures 100 }; Steps = @('board') }
    'board-1000'   = @{ Label = '白板 · 1,000 个元素'; Files = { @() }; Board = { New-BoardFixture $fixtures 1000 }; Steps = @('board') }
    'board-5000'   = @{ Label = '白板 · 5,000 个元素'; Files = { @() }; Board = { New-BoardFixture $fixtures 5000 }; Steps = @('board') }
    'board-images' = @{ Label = '白板 · 100 个元素 + 20 张大图'; Files = { @() }; Board = { New-BoardFixture $fixtures 100 20 }; Steps = @('board') }
    'board-cycles' = @{ Label = '白板 · 反复开关 8 次'; Files = { @() }; Board = { New-BoardFixture $fixtures 1000 }; Steps = @('cycles') }
    'board-doc'    = @{ Label = '文档内嵌 20 块白板'; Files = { New-BoardDocFixture $fixtures }; Steps = @('scroll', 'minimize') }

    'workspace-home' = @{ Label = '主页 · 2,000 篇笔记的工作区'; Files = { @() }; Workspace = $true; Steps = @('minimize') }
    'workspace-doc'  = @{ Label = '大工作区里打开一篇（反向链接开）'; Files = { Join-Path (New-WorkspaceFixture $fixtures) 'index.md' }; Workspace = $true; Prefs = @{ backlinks_open = $true }; Steps = @('type') }
    'english'        = @{ Label = '英文 1 MB · 拼写检查关'; Files = { New-EnglishFixture $fixtures }; Steps = @('type', 'scroll') }
    'english-spell'  = @{ Label = '英文 1 MB · 拼写检查开'; Files = { New-EnglishFixture $fixtures }; Prefs = @{ spell_check = $true }; Steps = @('type', 'scroll') }
    'save-large'     = @{ Label = '反复保存 1 MB 文档 30 次'; Files = { New-Fixtures $fixtures 'large' 1 1MB }; Copy = $true; Steps = @('save') }
    'agent'          = @{ Label = 'AI 工具接入 + 120 次调用'; Files = { New-Fixtures $fixtures 'large' 1 1MB }; Copy = $true; Prefs = @{ agent_enabled = $true; agent_confirm = 'relaxed' }; Steps = @('mcp') }
    'cycles'         = @{ Label = '20 个标签反复滚动、切换、最小化 8 圈'; Files = { New-Fixtures $fixtures 'small' 20 10KB }; Steps = @('cycles') }
}
$Only = @($Only | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
if ($Only.Count) { foreach ($k in @($scenarios.Keys)) { if ($k -notin $Only) { $scenarios.Remove($k) } } }
# 测试文档只在要用时生成
foreach ($sc in $scenarios.Values) {
    $sc.Files = @(& $sc.Files)
    if ($sc.Board) { $sc.Board = & $sc.Board }
    if ($sc.Workspace) {
        $root = New-WorkspaceFixture $fixtures
        $sc.Prefs = @{ last_folder = $root; workspaces = @($root) } + $(if ($sc.Prefs) { $sc.Prefs } else { @{} })
    }
}

$commit = (git -C (Join-Path $PSScriptRoot '..') rev-parse --short HEAD 2>$null)
Write-Host "Plume benchmark  builds=$($Label -join ',')  commit=$commit  runs=$Runs (+1 load-only warm-up)"
$meta = [ordered]@{
    Date      = (Get-Date).ToString('yyyy-MM-dd HH:mm')
    Commit    = $commit
    Builds    = [ordered]@{}
    Cpu       = (Get-CimInstance Win32_Processor).Name.Trim()
    Cores     = $CpuCount
    RamGB     = [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 1)
    Gpu       = @(Get-CimInstance Win32_VideoController | Where-Object { $_.CurrentRefreshRate } | ForEach-Object { "$($_.Name) @ $($_.CurrentRefreshRate) Hz" })
    Os        = (Get-CimInstance Win32_OperatingSystem).Caption + ' ' + [Environment]::OSVersion.Version.Build
    Runs      = $Runs
    IdleSec   = $IdleSeconds
    MinSec    = $MinimizedSeconds
    TypeChars = $TypeChars
}
for ($b = 0; $b -lt $Exe.Count; $b++) { $meta.Builds[$Label[$b]] = [ordered]@{ File = Split-Path $Exe[$b] -Leaf; SizeMB = MB (Get-Item $Exe[$b]).Length } }
$jsonPath = Join-Path $OutDir 'results.json'
$all = [ordered]@{}
foreach ($key in $scenarios.Keys) {
    $sc = $scenarios[$key]
    $bytes = ($sc.Files | ForEach-Object { (Get-Item $_).Length } | Measure-Object -Sum).Sum
    Write-Host "`n== $key  files=$($sc.Files.Count)  bytes=$bytes"
    $rows = @{}; foreach ($l in $Label) { $rows[$l] = @() }
    for ($i = 0; $i -le $Runs; $i++) {
        for ($b = 0; $b -lt $Exe.Count; $b++) {
            $tag = if ($i -eq 0) { 'warm-up' } else { "run $i" }
            Wait-Machine
            $r = Invoke-Run $Exe[$b] $sc $OutDir "$key-$($Label[$b])" ($i -eq 0)
            if ($i -eq 0) { continue }
            # 跑到一半有编译任务插进来：这轮作废重跑，最多重跑 3 次，还不行就留着并标出来
            for ($retry = 0; ((Test-Building) -or $r.BoardInputMissed) -and $retry -lt 3; $retry++) {
                Write-Host "  discarded a run (build running, or input went missing)"
                Wait-Machine
                $r = Invoke-Run $Exe[$b] $sc $OutDir "$key-$($Label[$b])" $false
            }
            if (Test-Building) { $r | Add-Member Disturbed 1 }
            Write-Host ("  {0,-6} {1,-8} ready={2,7:N1}ms cpu={3,6}ms{4} idle={5,5:N2}% wake={6}/s fps={7} amb={8}% priv={9}MB minWS={10}MB gpu={11}/{12}MB type={13}/{14}ms scroll={15}% f95={16}ms tab={17}ms min={18}%/{19}MB closed={20}MB" -f `
                $Label[$b], $tag, $r.ReadyMs, $r.LoadCpuMs, $(if ($r.SettleTimedOut) { '(TIMEOUT)' } else { '' }), $r.IdleCpuPct, $r.IdleWakeups, $r.IdleFps, $r.AmbientPct,
                $r.PrivateMB, $r.MinWsMB, $r.GpuDedMB, $r.GpuShrMB, $r.TypeLatP50, $r.TypeLatP95, $r.ScrollCpuPct, $r.ScrollFrameP95, $r.TabLatP50,
                $r.MinCpuPct, $r.MinPrivMB, $r.ClosedPrivMB)
            if ('board' -in $sc.Steps) {
                Write-Host ("         board open={0}ms idle={1}% priv={2}->{3}->{4}MB peak={5} pan={6}/{7}ms zoom={8}/{9} near={10}/{11} drag={12}/{13} draw={14}/{15} drawn={16} dragged={17}" -f $r.BoardOpenMs, $r.BoardIdleCyclePct,
                    $r.PrivateMB, $r.BoardPrivMB, $r.BoardClosedPrivMB, $r.BoardPeakPrivMB, $r.BoardPanFrameP50, $r.BoardPanFrameP95, $r.BoardZoomFrameP50, $r.BoardZoomFrameP95,
                    $r.BoardNearPanFrameP50, $r.BoardNearPanFrameP95, $r.BoardDragFrameP50, $r.BoardDragFrameP95, $r.BoardDrawFrameP50, $r.BoardDrawFrameP95, $r.BoardDrawn, $r.BoardDragged)
            }
            if ('cycles' -in $sc.Steps) { Write-Host "         cycles priv=$($r.CyclePriv -join ',') gpu=$($r.CycleGpu -join ',') open=$($r.CycleOpenFrameMs -join ',') gdi=$($r.CycleGdi -join ',') handles=$($r.CycleHandles -join ',')" }
            if ('save' -in $sc.Steps) { Write-Host "         save cpu=$($r.SaveCpuMsEach)ms/each priv=+$($r.SavePrivDeltaMB)MB history=$($r.HistoryVersions) ($($r.HistoryDiskMB)MB) grew=$($r.SaveFileGrowth)B" }
            if ('mcp' -in $sc.Steps) { Write-Host "         mcp live=$($r.McpLive) bridge=$($r.McpBridgePrivMB)MB read=$($r.McpReadMsP50)ms search=$($r.McpSearchMsP50)ms edit=$($r.McpEditMsP50)ms errors=$($r.McpReadErrors)/$($r.McpSearchErrors)/$($r.McpEditErrors) editPriv=$($r.McpEditPrivSeries -join ',')" }
            $rows[$Label[$b]] += $r
            Start-Sleep -Milliseconds 500
        }
    }
    $byBuild = [ordered]@{}
    foreach ($l in $Label) {
        $rs = $rows[$l]
        $stats = [ordered]@{}
        foreach ($m in $rs[0].PSObject.Properties.Name) {
            if ($m -cin $RawKeys) { if ($m -notlike 'Cycle*' -and $m -notlike '*PrivSeries') { $stats["${m}Pooled"] = Get-Pooled $rs $m } }
            else { $stats[$m] = Get-Stat $rs $m }
        }
        $stats.TimedOutRuns = @($rs | Where-Object SettleTimedOut).Count
        $stats.Runs = $rs
        $byBuild[$l] = $stats
    }
    # 每个场景结束就把原始结果写下来，中途停掉也不丢
    $all[$key] = [ordered]@{ Label = $sc.Label; Files = $sc.Files.Count; Bytes = $bytes; Builds = $byBuild }
    [ordered]@{ Meta = $meta; Scenarios = $all } | ConvertTo-Json -Depth 8 -Compress | Set-Content -Encoding utf8 $jsonPath
}

Write-Host "`nResults written to $jsonPath"
