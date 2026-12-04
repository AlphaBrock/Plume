<#
.SYNOPSIS
    Build Plume release binary and package the Windows installer (Inno Setup).
.EXAMPLE
    .\scripts\build-installer.ps1
    .\scripts\build-installer.ps1 -SkipCargoBuild
#>
[CmdletBinding()]
param(
    [switch]$SkipCargoBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$CargoToml = Join-Path $RepoRoot "Cargo.toml"
$IssPath = Join-Path $RepoRoot "installer\inno\Plume.iss"
$IcoPath = Join-Path $RepoRoot "installer\Plume.ico"
$ExePath = Join-Path $RepoRoot "target\release\Plume.exe"
$NoticesPath = Join-Path $RepoRoot "THIRD_PARTY_NOTICES.txt"
$OutDir = Join-Path $RepoRoot "dist"

$VersionMatch = Select-String -Path $CargoToml -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
if (-not $VersionMatch) {
    throw "Could not parse package version from $CargoToml"
}
$AppVersion = $VersionMatch.Matches[0].Groups[1].Value
Write-Host "Building Plume v$AppVersion ..." -ForegroundColor Cyan

if (-not $SkipCargoBuild) {
    Push-Location $RepoRoot
    try {
        $env:PLUME_EXPORT_ICO = "1"
        cargo build --release
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release failed with exit code $LASTEXITCODE"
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
Copy-Item -Force -Path $ExePath -Destination $DistExePath
$ExeHash = (Get-FileHash -Path $DistExePath -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -Path $DistShaPath -Value "$ExeHash  Plume.exe" -NoNewline -Encoding ascii

Write-Host "Installer built successfully: $InstallerPath" -ForegroundColor Green
Write-Host "Hot-update binary & checksum: $DistExePath ($ExeHash)" -ForegroundColor Green
