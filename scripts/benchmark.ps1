<#
.SYNOPSIS
  Plume 端到端性能基准：启动真实 Plume.exe，按场景测量加载耗时、CPU 与内存（含 GPU 显存与子进程）。

.DESCRIPTION
  每轮启动都使用独立的 USERNAME / APPDATA，既不会把文件转交给已在运行的 Plume，也不会读到上一轮的会话与恢复文件。
  加载耗时来自 PLUME_BENCH_LOG 里程碑（距进程创建的毫秒数）：
    first_frame  首帧（小文档在窗口创建时同步解析，标 with_doc，首帧即已渲染）
    doc_ready    其余每个文件（含转到后台解析的大文档）解析完成、装入标签后的下一帧
  场景：空启动基线、单文件（小 / 大 / 超大）、多文件（小 / 大）。每个场景先丢弃 1 轮预热，再取 -Runs 轮的中位数与最小/最大值。

.EXAMPLE
  cargo build --release
  pwsh -File scripts/benchmark.ps1 -Runs 5
#>
param(
    [string]$Exe = (Join-Path $PSScriptRoot '..\target\release\Plume.exe'),
    [int]$Runs = 5,
    [int]$IdleSeconds = 10,
    [int]$ScrollTicks = 150,
    [string]$OutDir = (Join-Path ([IO.Path]::GetTempPath()) 'plume-bench'),
    [string]$FixtureDir = '',
    [string[]]$Only = @()
)

$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path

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
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }

    public static IntPtr FindMainWindow(int pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h) && GetWindow(h, 4) == IntPtr.Zero) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    public static void Wheel(IntPtr hwnd, int delta) {
        RECT r; GetWindowRect(hwnd, out r);
        int x = (r.Left + r.Right) / 2, y = (r.Top + r.Bottom) / 2;
        long w = ((long)(short)delta << 16) & 0xFFFF0000L;
        long l = ((long)(y & 0xFFFF) << 16) | (long)(x & 0xFFFF);
        PostMessage(hwnd, 0x020A, new IntPtr(w), new IntPtr(l));
    }
}
'@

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

function Get-MsSinceStart([Diagnostics.Process]$P) { ((Get-Date) - $P.StartTime).TotalMilliseconds }

function Read-Marks([string]$Log) {
    if (-not (Test-Path $Log)) { return @() }
    @(Get-Content $Log -ErrorAction SilentlyContinue | ForEach-Object {
        $parts = $_ -split ' ', 3
        [pscustomobject]@{ Ms = [double]$parts[0]; Event = $parts[1]; Detail = if ($parts.Count -gt 2) { $parts[2].Trim() } else { '' } }
    })
}

function MB([double]$b) { [math]::Round($b / 1MB, 1) }

# ---------------------------------------------------------------- 单轮
function Invoke-Run([string[]]$Files, [string]$Work, [bool]$Scroll) {
    $profile = Join-Path $Work ('profile-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Force $profile | Out-Null
    $log = Join-Path $profile 'bench.log'

    $psi = [Diagnostics.ProcessStartInfo]::new($Exe)
    $psi.UseShellExecute = $false
    foreach ($f in $Files) { $psi.ArgumentList.Add($f) }
    $psi.Environment['USERNAME'] = 'plumebench'
    $psi.Environment['APPDATA'] = $profile
    $psi.Environment['PLUME_BENCH_LOG'] = $log
    $p = [Diagnostics.Process]::Start($psi)
    $procId = $p.Id
    try {
        # 1) 等首帧与所有文档就绪
        $deadline = [DateTime]::Now.AddSeconds(120)
        $hwnd = [IntPtr]::Zero; $windowMs = $null
        while ($true) {
            if ($p.HasExited) { throw "Plume exited early (code $($p.ExitCode))" }
            if ($hwnd -eq [IntPtr]::Zero) {
                $hwnd = [BenchWin]::FindMainWindow($procId)
                if ($hwnd -ne [IntPtr]::Zero) { $windowMs = Get-MsSinceStart $p }
            }
            $marks = Read-Marks $log
            $first = $marks | Where-Object Event -eq 'first_frame' | Select-Object -First 1
            $docs = @($marks | Where-Object Event -eq 'doc_ready')
            # 首个文件若已在首帧前同步解析（first_frame with_doc），其余每个文件各记一次 doc_ready；大文档转到后台时也记 doc_ready
            $need = if ($first -and $first.Detail -eq 'with_doc') { $Files.Count - 1 } else { $Files.Count }
            if ($first -and $docs.Count -ge $need -and $hwnd -ne [IntPtr]::Zero) { break }
            if ([DateTime]::Now -gt $deadline) { throw 'timeout waiting for documents' }
            Start-Sleep -Milliseconds 20
        }
        $mainMs = ($marks | Where-Object Event -eq 'main' | Select-Object -First 1).Ms
        $readyMs = if ($need -gt 0) { ($docs | Measure-Object Ms -Maximum).Maximum } else { $first.Ms }
        $firstFrameMs = $first.Ms

        # 2) 等 CPU 安静（连续 3 个 250 ms 窗口 CPU 占用都低于 1 核的 2%），这段 CPU 时间计为加载 CPU
        $quiet = 0
        $prev = $p.TotalProcessorTime.TotalMilliseconds
        while ($quiet -lt 3) {
            Start-Sleep -Milliseconds 250
            $p.Refresh()
            $now = $p.TotalProcessorTime.TotalMilliseconds
            if (($now - $prev) -lt 5) { $quiet++ } else { $quiet = 0 }
            $prev = $now
            if ([DateTime]::Now -gt $deadline) { break }
        }
        $settledMs = (Get-MsSinceStart $p) - 750
        $loadCpuMs = $p.TotalProcessorTime.TotalMilliseconds
        $p.Refresh()
        $peakWs = $p.PeakWorkingSet64
        $peakPrivate = $p.PeakPagedMemorySize64

        # 3) 空闲：静置 IdleSeconds（覆盖 6 秒后 syntect 释放），统计空闲 CPU 并采稳态内存
        $c0 = $p.TotalProcessorTime.TotalMilliseconds
        Start-Sleep -Seconds $IdleSeconds
        $p.Refresh()
        $idlePct = ($p.TotalProcessorTime.TotalMilliseconds - $c0) / ($IdleSeconds * 10)
        $gpu = Get-GpuBytes $procId
        $kids = Get-Children $procId
        $result = [ordered]@{
            WindowMs     = [math]::Round($windowMs)
            FirstFrameMs = $firstFrameMs
            MainMs       = $mainMs
            ReadyMs      = $readyMs
            SettledMs    = [math]::Round($settledMs)
            LoadCpuMs    = [math]::Round($loadCpuMs)
            IdleCpuPct   = [math]::Round($idlePct, 2)
            PrivateMB    = MB $p.PrivateMemorySize64
            WorkingSetMB = MB $p.WorkingSet64
            PeakPrivMB   = MB $peakPrivate
            PeakWsMB     = MB $peakWs
            GpuDedMB     = MB $gpu.Dedicated
            GpuShrMB     = MB $gpu.Shared
            Children     = $kids.Count
            ChildPrivMB  = MB (($kids | ForEach-Object { (Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue).PrivateMemorySize64 } | Measure-Object -Sum).Sum)
        }

        # 4) 滚动：向窗口投递滚轮消息（每 20 ms 一格向下），统计滚动期间与随后 1 秒的 CPU 和内存
        if ($Scroll) {
            $c0 = $p.TotalProcessorTime.TotalMilliseconds
            $sw = [Diagnostics.Stopwatch]::StartNew()
            for ($i = 0; $i -lt $ScrollTicks; $i++) {
                [BenchWin]::Wheel($hwnd, -120)
                Start-Sleep -Milliseconds 20
            }
            Start-Sleep -Seconds 1
            $p.Refresh()
            $elapsed = $sw.Elapsed.TotalMilliseconds
            $result.ScrollCpuPct = [math]::Round(($p.TotalProcessorTime.TotalMilliseconds - $c0) / $elapsed * 100, 1)
            $result.ScrollPrivMB = MB $p.PrivateMemorySize64
            $result.ScrollPeakWsMB = MB $p.PeakWorkingSet64
        }
        [pscustomobject]$result
    }
    finally {
        Get-Children $procId | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
        if (-not $p.HasExited) { Stop-Process -Id $procId -Force -ErrorAction SilentlyContinue; $p.WaitForExit(5000) | Out-Null }
        Remove-Item -Recurse -Force $profile -ErrorAction SilentlyContinue
    }
}

function Get-Stat([object[]]$Rows, [string]$Name) {
    $v = @($Rows | ForEach-Object { $_.$Name } | Where-Object { $_ -ne $null } | Sort-Object)
    if ($v.Count -eq 0) { return $null }
    $mid = if ($v.Count % 2) { $v[[int][math]::Floor($v.Count / 2)] } else { ($v[$v.Count / 2 - 1] + $v[$v.Count / 2]) / 2 }
    [pscustomobject]@{ Median = [math]::Round($mid, 2); Min = $v[0]; Max = $v[-1] }
}

# ---------------------------------------------------------------- 场景
New-Item -ItemType Directory -Force $OutDir | Out-Null
$fixtures = if ($FixtureDir) { $FixtureDir } else { Join-Path $OutDir 'fixtures' }
$scenarios = [ordered]@{
    'baseline'     = @{ Label = '空启动（无文档）'; Files = @() }
    'single-small' = @{ Label = '单文件 · 小（10 KB）'; Files = @(New-Fixtures $fixtures 'small' 1 10KB) }
    'single-large' = @{ Label = '单文件 · 大（1 MB）'; Files = @(New-Fixtures $fixtures 'large' 1 1MB) }
    'single-huge'  = @{ Label = '单文件 · 超大（5 MB）'; Files = @(New-Fixtures $fixtures 'huge' 1 5MB) }
    'multi-small'  = @{ Label = '多文件 · 小（20 × 10 KB）'; Files = @(New-Fixtures $fixtures 'small' 20 10KB) }
    'multi-large'  = @{ Label = '多文件 · 大（10 × 1 MB）'; Files = @(New-Fixtures $fixtures 'large' 10 1MB) }
}
$Only = @($Only | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
if ($Only.Count) { foreach ($k in @($scenarios.Keys)) { if ($k -notin $Only) { $scenarios.Remove($k) } } }

$commit = (git -C (Join-Path $PSScriptRoot '..') rev-parse --short HEAD 2>$null)
Write-Host "Plume benchmark  exe=$Exe  commit=$commit  runs=$Runs (+1 warm-up)"
$all = [ordered]@{}
foreach ($key in $scenarios.Keys) {
    $sc = $scenarios[$key]
    $bytes = ($sc.Files | ForEach-Object { (Get-Item $_).Length } | Measure-Object -Sum).Sum
    Write-Host "`n== $key  files=$($sc.Files.Count)  bytes=$bytes"
    $rows = @()
    for ($i = 0; $i -le $Runs; $i++) {
        $r = Invoke-Run $sc.Files $OutDir ($sc.Files.Count -gt 0)
        $tag = if ($i -eq 0) { 'warm-up' } else { "run $i" }
        Write-Host ("  {0,-8} ready={1,7:N1}ms settled={2,6}ms cpu={3,6}ms idle={4,5:N2}% priv={5,6}MB ws={6,6}MB peakWS={7,6}MB gpu={8}/{9}MB kids={10} scroll={11}%" -f `
            $tag, $r.ReadyMs, $r.SettledMs, $r.LoadCpuMs, $r.IdleCpuPct, $r.PrivateMB, $r.WorkingSetMB, $r.PeakWsMB, $r.GpuDedMB, $r.GpuShrMB, $r.Children, $r.ScrollCpuPct)
        if ($i -gt 0) { $rows += $r }
        Start-Sleep -Milliseconds 500
    }
    $stats = [ordered]@{ Label = $sc.Label; Files = $sc.Files.Count; Bytes = $bytes }
    foreach ($m in $rows[0].PSObject.Properties.Name) { $stats[$m] = Get-Stat $rows $m }
    $stats.Runs = $rows
    $all[$key] = $stats
}

$meta = [ordered]@{
    Date    = (Get-Date).ToString('yyyy-MM-dd HH:mm')
    Commit  = $commit
    Cpu     = (Get-CimInstance Win32_Processor).Name.Trim()
    RamGB   = [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 1)
    Os      = (Get-CimInstance Win32_OperatingSystem).Caption + ' ' + [Environment]::OSVersion.Version.Build
    Runs    = $Runs
    IdleSec = $IdleSeconds
}
$jsonPath = Join-Path $OutDir 'results.json'
[ordered]@{ Meta = $meta; Scenarios = $all } | ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8 $jsonPath
Write-Host "`nResults written to $jsonPath"
