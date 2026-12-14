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
  每轮按顺序跑这些阶段（不适用的跳过）：
    加载 → 前台空闲 → 打字（单文件）→ 滚动 → 切换标签（多文件）→ 最小化 → 关闭全部标签（多文件）
  每个场景先丢弃 1 轮预热，再取 -Runs 轮。给多个 -Exe 时按轮交替运行各个构建（A/B），机器条件相同。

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
    [string[]]$Only = @()
)

$ErrorActionPreference = 'Stop'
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

    public static void Wheel(IntPtr hwnd, int delta) {
        RECT r; GetWindowRect(hwnd, out r);
        int x = (r.Left + r.Right) / 2, y = (r.Top + r.Bottom) / 2;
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

# 进程所有线程累计的上下文切换次数：两次相减即为这段时间里线程被唤醒的次数（衡量空闲能耗的常用指标）
function Get-ContextSwitches([int]$ProcessId) {
    $t = Get-CimInstance Win32_PerfRawData_PerfProc_Thread -Filter "IDProcess=$ProcessId" -ErrorAction SilentlyContinue
    [double](($t | Measure-Object ContextSwitchesPersec -Sum).Sum)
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
    [pscustomobject]@{
        CpuMs   = $P.TotalProcessorTime.TotalMilliseconds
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
    $cs0 = Get-ContextSwitches $P.Id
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
    $cs1 = Get-ContextSwitches $P.Id
    $wall = ($s1.Wall - $s0.Wall) / [Diagnostics.Stopwatch]::Frequency
    $cpu = $s1.CpuMs - $s0.CpuMs
    $frames = @(Read-Marks $Log 'frame' | Where-Object { $_.Ms -ge $ms0 -and $_.Ms -le $ms1 })
    $ambient = ((($sys1 - $sys0) / 10000.0) - $cpu) / ($wall * 1000 * $CpuCount) * 100
    [pscustomobject]@{
        Ms0 = $ms0; Ms1 = $ms1; Wall = $wall
        CpuPct     = [math]::Round($cpu / ($wall * 10), 2)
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

# ---------------------------------------------------------------- 单轮
function Invoke-Run([string]$ExePath, [hashtable]$Sc, [string]$Work) {
    $Files = $Sc.Files
    $profile = Join-Path $Work ('profile-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Force $profile | Out-Null
    $log = Join-Path $profile 'bench.log'

    $psi = [Diagnostics.ProcessStartInfo]::new($ExePath)
    $psi.UseShellExecute = $false
    foreach ($f in $Files) { $psi.ArgumentList.Add($f) }
    $psi.Environment['USERNAME'] = 'plumebench'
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

        # 等 CPU 安静：连续 3 个 250 ms 窗口 CPU 占用都低于单核 2%；120 秒仍不安静记为超时
        $quiet = 0; $timedOut = $false
        $settleDeadline = [DateTime]::Now.AddSeconds(120)
        $prev = $p.TotalProcessorTime.TotalMilliseconds
        while ($quiet -lt 3) {
            Start-Sleep -Milliseconds 250
            $p.Refresh()
            $now = $p.TotalProcessorTime.TotalMilliseconds
            if (($now - $prev) -lt 5) { $quiet++ } else { $quiet = 0 }
            $prev = $now
            if ([DateTime]::Now -gt $settleDeadline) { $timedOut = $true; break }
        }
        $settled = Get-Snapshot $p
        $result.WindowMs = [math]::Round($windowMs)
        $result.FirstFrameMs = $first.Ms
        $result.ReadyMs = $readyMs
        $result.SettledMs = [math]::Round((Get-ProcMs $p) - $(if ($timedOut) { 0 } else { 750 }))
        $result.SettleTimedOut = $timedOut
        $result.LoadCpuMs = [math]::Round($settled.CpuMs)
        $result.IoReadMB = MB $settled.ReadB

        # ---- 2) 前台空闲
        $w = Measure-Window $p $log $IdleSeconds
        $gpu = Get-GpuBytes $procId
        $kids = Get-Children $procId
        $result.IdleCpuPct = $w.CpuPct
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

        # ---- 3) 打字（单文件）：点到 H1 行尾，按固定间隔投递字符
        if ($Sc.Type) {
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
            $result.TypeFrameP95 = Get-Pct $tw.FrameCosts 95
            $result.TypeLat = $lat.E2E
            $result.TypeAppLat = $lat.App
            $result.TypeLatP50 = Get-Pct $lat.E2E 50
            $result.TypeLatP95 = Get-Pct $lat.E2E 95
            $result.TypeLatMax = Get-Pct $lat.E2E 100
            $result.TypeMissed = $TypeChars - $lat.E2E.Count
            $result.TypePrivDeltaMB = MB ($tw.End.Private - $priv0)
        }

        # ---- 4) 滚动：每 20 ms 一格向下，统计滚动期间及随后 1 秒
        if ($Files.Count -gt 0) {
            $sw = Measure-Window $p $log 0 {
                for ($i = 0; $i -lt $ScrollTicks; $i++) { [BenchWin]::Wheel($hwnd, -120); Start-Sleep -Milliseconds 20 }
                Start-Sleep -Seconds 1
            }
            $result.ScrollCpuPct = [math]::Round($sw.CpuPct, 1)
            $result.ScrollFps = $sw.Fps
            $result.ScrollFrames = $sw.FrameCosts
            $result.ScrollFrameP50 = Get-Pct $sw.FrameCosts 50
            $result.ScrollFrameP95 = Get-Pct $sw.FrameCosts 95
            $result.ScrollFrameP99 = Get-Pct $sw.FrameCosts 99
            $result.ScrollSlowPct = if ($sw.FrameCosts.Count) { [math]::Round(@($sw.FrameCosts | Where-Object { $_ -gt 16.7 }).Count / $sw.FrameCosts.Count * 100, 1) } else { $null }
            $result.ScrollPrivMB = MB $sw.End.Private
        }

        # ---- 5) 切换标签（多文件）：在最右两个可见标签之间来回点
        if ($Files.Count -gt 1) {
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
            $result.TabPrivMB = MB $tw.End.Private
        }

        # ---- 6) 最小化：先等 3 秒让最小化后的收缩完成，再统计
        [BenchWin]::SysCommand($hwnd, 0xF020)
        Start-Sleep -Seconds 3
        $mw = Measure-Window $p $log $MinimizedSeconds
        $result.MinCpuPct = $mw.CpuPct
        $result.MinWakeups = $mw.Wakeups
        $result.MinFps = $mw.Fps
        $result.MinPrivMB = MB $mw.End.Private
        $result.MinWsMB = MB $mw.End.Ws
        [BenchWin]::SysCommand($hwnd, 0xF120)
        Start-Sleep -Seconds 2

        # ---- 7) 关闭全部标签（多文件）：中键逐个关掉最左边的标签，回到主页静置后看内存回落了多少
        if ($Files.Count -gt 1) {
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
        }

        $p.Refresh()
        $result.PeakPrivMB = MB $p.PeakPagedMemorySize64
        $result.PeakWsMB = MB $p.PeakWorkingSet64
        [pscustomobject]$result
    }
    finally {
        Get-Children $procId | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
        if (-not $p.HasExited) { Stop-Process -Id $procId -Force -ErrorAction SilentlyContinue; $p.WaitForExit(5000) | Out-Null }
        Remove-Item -Recurse -Force $profile -ErrorAction SilentlyContinue
    }
}

# 原始样本数组（逐次延迟、逐帧耗时、每秒内存）不做中位数，只汇总分位数
$RawKeys = @('PrivSeries', 'TypeLat', 'TypeAppLat', 'ScrollFrames', 'TabLat')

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
$scenarios = [ordered]@{
    'baseline'     = @{ Label = '空启动（无文档）'; Files = @() }
    'single-small' = @{ Label = '单文件 · 小（10 KB）'; Files = @(New-Fixtures $fixtures 'small' 1 10KB); Type = $true }
    'single-large' = @{ Label = '单文件 · 大（1 MB）'; Files = @(New-Fixtures $fixtures 'large' 1 1MB); Type = $true }
    'single-huge'  = @{ Label = '单文件 · 超大（5 MB）'; Files = @(New-Fixtures $fixtures 'huge' 1 5MB); Type = $true }
    'single-media' = @{ Label = '单文件 · 富内容（30 图表 / 公式 / 15 图片）'; Files = @(New-MediaFixture $fixtures); Type = $true }
    'multi-small'  = @{ Label = '多文件 · 小（20 × 10 KB）'; Files = @(New-Fixtures $fixtures 'small' 20 10KB) }
    'multi-large'  = @{ Label = '多文件 · 大（10 × 1 MB）'; Files = @(New-Fixtures $fixtures 'large' 10 1MB) }
}
$Only = @($Only | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
if ($Only.Count) { foreach ($k in @($scenarios.Keys)) { if ($k -notin $Only) { $scenarios.Remove($k) } } }

$commit = (git -C (Join-Path $PSScriptRoot '..') rev-parse --short HEAD 2>$null)
Write-Host "Plume benchmark  builds=$($Label -join ',')  commit=$commit  runs=$Runs (+1 warm-up)"
$all = [ordered]@{}
foreach ($key in $scenarios.Keys) {
    $sc = $scenarios[$key]
    $bytes = ($sc.Files | ForEach-Object { (Get-Item $_).Length } | Measure-Object -Sum).Sum
    Write-Host "`n== $key  files=$($sc.Files.Count)  bytes=$bytes"
    $rows = @{}; foreach ($l in $Label) { $rows[$l] = @() }
    for ($i = 0; $i -le $Runs; $i++) {
        for ($b = 0; $b -lt $Exe.Count; $b++) {
            $r = Invoke-Run $Exe[$b] $sc $OutDir
            $tag = if ($i -eq 0) { 'warm-up' } else { "run $i" }
            Write-Host ("  {0,-6} {1,-8} ready={2,7:N1}ms cpu={3,6}ms{4} idle={5,5:N2}% wake={6}/s fps={7} amb={8}% priv={9}MB minWS={10}MB gpu={11}/{12}MB type={13}/{14}ms scroll={15}% f95={16}ms tab={17}ms min={18}%/{19}MB closed={20}MB" -f `
                $Label[$b], $tag, $r.ReadyMs, $r.LoadCpuMs, $(if ($r.SettleTimedOut) { '(TIMEOUT)' } else { '' }), $r.IdleCpuPct, $r.IdleWakeups, $r.IdleFps, $r.AmbientPct,
                $r.PrivateMB, $r.MinWsMB, $r.GpuDedMB, $r.GpuShrMB, $r.TypeLatP50, $r.TypeLatP95, $r.ScrollCpuPct, $r.ScrollFrameP95, $r.TabLatP50,
                $r.MinCpuPct, $r.MinPrivMB, $r.ClosedPrivMB)
            if ($i -gt 0) { $rows[$Label[$b]] += $r }
            Start-Sleep -Milliseconds 500
        }
    }
    $byBuild = [ordered]@{}
    foreach ($l in $Label) {
        $rs = $rows[$l]
        $stats = [ordered]@{}
        foreach ($m in $rs[0].PSObject.Properties.Name) {
            if ($m -in $RawKeys) { if ($m -ne 'PrivSeries') { $stats["${m}Pooled"] = Get-Pooled $rs $m } }
            else { $stats[$m] = Get-Stat $rs $m }
        }
        $stats.TimedOutRuns = @($rs | Where-Object SettleTimedOut).Count
        $stats.Runs = $rs
        $byBuild[$l] = $stats
    }
    $all[$key] = [ordered]@{ Label = $sc.Label; Files = $sc.Files.Count; Bytes = $bytes; Builds = $byBuild }
}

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
for ($b = 0; $b -lt $Exe.Count; $b++) { $meta.Builds[$Label[$b]] = $Exe[$b] }
$jsonPath = Join-Path $OutDir 'results.json'
[ordered]@{ Meta = $meta; Scenarios = $all } | ConvertTo-Json -Depth 8 -Compress | Set-Content -Encoding utf8 $jsonPath
Write-Host "`nResults written to $jsonPath"
