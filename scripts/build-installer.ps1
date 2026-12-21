<#
.SYNOPSIS
    Sync version from CHANGELOG.md, build Plume release binary, extract release notes,
    and package the Windows installer (Inno Setup).
.DESCRIPTION
    CHANGELOG.md (and CHANGELOG.zh-CN.md) is the single source of truth for release version
    and release notes:
    - Reads the top `## [X.Y.Z]` release entry from CHANGELOG.md and verifies CHANGELOG.zh-CN.md matches.
    - Automatically keeps Cargo.toml `[package] version` (and README version badge / installer link)
      in sync so bumping a version requires zero Rust source or Plume.iss edits.
    - Extracts the current release notes to dist\RELEASE_NOTES.md & dist\RELEASE_NOTES.zh-CN.md.
.EXAMPLE
    .\scripts\build-installer.ps1
    .\scripts\build-installer.ps1 -SyncOnly
    .\scripts\build-installer.ps1 -SkipCargoBuild
    .\scripts\build-installer.ps1 -NoSyncDocs
#>
[CmdletBinding()]
param(
    [switch]$SkipCargoBuild,
    [switch]$SyncOnly,
    [switch]$NoSyncDocs
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$CargoToml = Join-Path $RepoRoot "Cargo.toml"
$ChangelogEn = Join-Path $RepoRoot "CHANGELOG.md"
$ChangelogZh = Join-Path $RepoRoot "CHANGELOG.zh-CN.md"
$ReadmeEn = Join-Path $RepoRoot "README.md"
$ReadmeZh = Join-Path $RepoRoot "README.zh-CN.md"
$IssPath = Join-Path $RepoRoot "installer\inno\Plume.iss"
$IcoPath = Join-Path $RepoRoot "installer\Plume.ico"
$TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $RepoRoot "target" }
$ExePath = Join-Path $TargetDir "release\Plume.exe"
$NoticesPath = Join-Path $RepoRoot "THIRD_PARTY_NOTICES.txt"
$OutDir = Join-Path $RepoRoot "dist"

function Parse-LatestChangelogSection {
    param([Parameter(Mandatory)][string]$Path)
    if (-not (Test-Path $Path)) {
        throw "Changelog file not found: $Path"
    }
    $lines = Get-Content -Path $Path -Encoding UTF8
    $version = $null
    $heading = $null
    $body = New-Object System.Collections.Generic.List[string]
    $inSection = $false
    foreach ($line in $lines) {
        if ($line -match '^\s*##\s+\[?v?([0-9]+\.[0-9]+\.[0-9]+(?:[-+][^\s\]]+)?)\]?(?:\s*-\s*(.*))?$') {
            if (-not $inSection) {
                $version = $Matches[1].Trim()
                $heading = $line.Trim()
                $inSection = $true
                continue
            } else {
                break
            }
        }
        if ($inSection) {
            $body.Add($line)
        }
    }
    if (-not $version) {
        throw "Could not parse latest release version from $Path (expected '## [X.Y.Z] - YYYY-MM-DD')"
    }
    $notes = ($body -join "`n").Trim()
    [PSCustomObject]@{
        Version = $version
        Heading = $heading
        Notes   = "$heading`n`n$notes`n"
    }
}

$EnRelease = Parse-LatestChangelogSection -Path $ChangelogEn
$ZhRelease = Parse-LatestChangelogSection -Path $ChangelogZh
if ($EnRelease.Version -ne $ZhRelease.Version) {
    throw "Version mismatch between CHANGELOG.md ($($EnRelease.Version)) and CHANGELOG.zh-CN.md ($($ZhRelease.Version)). Please keep both changelogs aligned."
}
$AppVersion = $EnRelease.Version
Write-Host "Release version from CHANGELOG: v$AppVersion" -ForegroundColor Cyan

# 自动同步 Cargo.toml 的 [package] version，确保单一版本号来源
$CargoRaw = Get-Content -Path $CargoToml -Raw -Encoding UTF8
$PkgRegex = [regex]'(?ms)(\[package\].*?^\s*version\s*=\s*")([^"]+)(")'
$PkgMatch = $PkgRegex.Match($CargoRaw)
if (-not $PkgMatch.Success) {
    throw "Could not locate [package] version in $CargoToml"
}
$CurrentCargoVersion = $PkgMatch.Groups[2].Value
if ($CurrentCargoVersion -ne $AppVersion) {
    $UpdatedCargo = $PkgRegex.Replace($CargoRaw, ('${1}' + $AppVersion + '${3}'), 1)
    [System.IO.File]::WriteAllText($CargoToml, $UpdatedCargo, [System.Text.UTF8Encoding]::new($false))
    Write-Host "Synced Cargo.toml version: $CurrentCargoVersion -> $AppVersion" -ForegroundColor Yellow
}

# 同步 README 中的版本徽章与安装包文件名（可使用 -NoSyncDocs 跳过）
if (-not $NoSyncDocs) {
    foreach ($ReadmePath in @($ReadmeEn, $ReadmeZh)) {
        if (-not (Test-Path $ReadmePath)) { continue }
        $Raw = Get-Content -Path $ReadmePath -Raw -Encoding UTF8
        $Next = $Raw
        $Next = [regex]::Replace($Next, 'badge/version-v[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?-', "badge/version-v$AppVersion-")
        $Next = [regex]::Replace($Next, 'alt="Version [0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?"', "alt=`"Version $AppVersion`"")
        $Next = [regex]::Replace($Next, 'alt="版本 [0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?"', "alt=`"版本 $AppVersion`"")
        $Next = [regex]::Replace($Next, 'Plume-Setup-[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?-x64\.exe', "Plume-Setup-$AppVersion-x64.exe")
        if ($Next -ne $Raw) {
            [System.IO.File]::WriteAllText($ReadmePath, $Next, [System.Text.UTF8Encoding]::new($false))
            Write-Host "Synced $(Split-Path -Leaf $ReadmePath) to v$AppVersion" -ForegroundColor Yellow
        }
    }
}

if ($SyncOnly) {
    Write-Host "Version sync complete (v$AppVersion)." -ForegroundColor Green
    exit 0
}

Write-Host "Building Plume v$AppVersion ..." -ForegroundColor Cyan

if (-not $SkipCargoBuild) {
    Push-Location $RepoRoot
    try {
        $env:PLUME_EXPORT_ICO = "1"
        cargo build --release --locked
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release --locked failed with exit code $LASTEXITCODE"
        }
    } finally {
        Remove-Item Env:PLUME_EXPORT_ICO -ErrorAction SilentlyContinue
        Pop-Location
    }
}

if (-not (Test-Path $ExePath)) {
    throw "Release binary not found: $ExePath"
}
if (-not (Test-Path $IcoPath)) {
    throw "Installer icon not found: $IcoPath (run without -SkipCargoBuild to generate from icon.svg)"
}

$IsccCandidates = @(
    (Get-Command iscc -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -ErrorAction SilentlyContinue),
    "C:\Program Files\Inno Setup 7\ISCC.exe",
    "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
    "C:\Program Files\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) }

$Iscc = $IsccCandidates | Select-Object -First 1
if (-not $Iscc) {
    throw "Inno Setup compiler (ISCC.exe) not found. Please install Inno Setup 6 or 7."
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Write-Host "Compiling Inno Setup installer with $Iscc ..." -ForegroundColor Cyan
$MaxAttempts = 3
for ($Attempt = 1; $Attempt -le $MaxAttempts; $Attempt++) {
    & $Iscc `
        "/DMyAppVersion=$AppVersion" `
        "/DAppExePath=$ExePath" `
        "/DNoticesPath=$NoticesPath" `
        "/DOutputDir=$OutDir" `
        "/DSetupIconPath=$IcoPath" `
        $IssPath

    if ($LASTEXITCODE -eq 0) {
        break
    }
    if ($Attempt -lt $MaxAttempts) {
        Write-Warning "ISCC.exe failed (attempt $Attempt/$MaxAttempts, exit code $LASTEXITCODE); retrying shortly in case antivirus scanned the output file..."
        Start-Sleep -Seconds 2
    } else {
        throw "ISCC.exe failed with exit code $LASTEXITCODE"
    }
}

$InstallerPath = Join-Path $OutDir "Plume-Setup-$AppVersion-x64.exe"
$DistExePath = Join-Path $OutDir "Plume.exe"
$DistShaPath = Join-Path $OutDir "Plume.exe.sha256"
$DistZipName = "Plume-$AppVersion-windows-x64.zip"
$DistZipPath = Join-Path $OutDir $DistZipName
$DistZipShaPath = "$DistZipPath.sha256"
$DistNotesEn = Join-Path $OutDir "RELEASE_NOTES.md"
$DistNotesZh = Join-Path $OutDir "RELEASE_NOTES.zh-CN.md"

Copy-Item -Force -Path $ExePath -Destination $DistExePath
$ExeHash = (Get-FileHash -Path $DistExePath -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -Path $DistShaPath -Value "$ExeHash  Plume.exe" -NoNewline -Encoding ascii

# 热更新包：压缩后的 Plume.exe（应用内一键热更新下载这个 zip，解压出 Plume.exe 换壳）
if (Test-Path -LiteralPath $DistZipPath) { Remove-Item -LiteralPath $DistZipPath -Force }
Compress-Archive -LiteralPath $DistExePath -DestinationPath $DistZipPath -CompressionLevel Optimal
$ZipHash = (Get-FileHash -Path $DistZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -Path $DistZipShaPath -Value "$ZipHash  $DistZipName" -NoNewline -Encoding ascii
[System.IO.File]::WriteAllText($DistNotesEn, $EnRelease.Notes, [System.Text.UTF8Encoding]::new($false))
[System.IO.File]::WriteAllText($DistNotesZh, $ZhRelease.Notes, [System.Text.UTF8Encoding]::new($false))

Write-Host "Installer built successfully: $InstallerPath" -ForegroundColor Green
Write-Host "Hot-update binary & checksum: $DistExePath ($ExeHash)" -ForegroundColor Green
Write-Host "Hot-update package & checksum: $DistZipPath ($ZipHash)" -ForegroundColor Green
Write-Host "Release notes extracted: $DistNotesEn, $DistNotesZh" -ForegroundColor Green
