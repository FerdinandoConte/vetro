<#
.SYNOPSIS
  Builds the unsigned per-user NSIS installer (Vetro.exe + vetro-engine.exe + FFmpeg DLLs + VDD files + third-party notices).

.DESCRIPTION
  1. tools/fetch-tauri-cli.ps1, fetch-ffmpeg.ps1 and fetch-vdd.ps1 (pinned, SHA-256 checked, skipped when already there)
  2. tools/gen-notices.ps1 (target/installer/THIRD-PARTY-NOTICES.md); with -Version it refuses GPL-only libraries in the FFmpeg build
  3. cargo build --release -p vetro-engine
  4. cargo tauri build with the pinned tauri-cli (never the one on PATH, so CI and your PC build the same way)
  5. tools/check-crt.ps1 on both executables (no dynamic Visual C++ runtime)
  The result is target/release/bundle/nsis/Vetro_<version>_x64-setup.exe. It is NOT signed (Windows SmartScreen warns).
  Nothing is installed or run; no administrator rights. Run it only when the PC is idle (CLAUDE.md, machine etiquette).

.PARAMETER Version
  Version of the installer, e.g. 0.1.0-pre1 (the release workflow derives it from the tag). Default: the one in tauri.conf.json.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\build-installer.ps1
#>
[CmdletBinding()]
param([string]$Version = '')

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

function Invoke-Step([string]$Name, [scriptblock]$Block) {
    Write-Host "== $Name"
    & $Block
    if ($LASTEXITCODE -ne 0) { throw "$Name failed with exit code $LASTEXITCODE" }
}

Invoke-Step 'fetch-tauri-cli' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-tauri-cli.ps1 }
$env:PATH = (Join-Path $RepoRoot 'third_party\tauri-cli') + ';' + $env:PATH
Invoke-Step 'fetch-ffmpeg' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-ffmpeg.ps1 }
Invoke-Step 'fetch-vdd' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-vdd.ps1 }
# GPL-only code in the FFmpeg build (issue #67) is tolerated in a PR/CI build (no -Version) and refused in a release.
[string[]]$noticeArgs = if ($Version) { @() } else { @('-AllowGplDeps') }
Invoke-Step 'gen-notices' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\gen-notices.ps1 @noticeArgs }
Invoke-Step 'cargo build engine' { cargo build --release -p vetro-engine }

# Config overlays, merged in order by tauri-cli: the bundle, then the version (a file: no quoting trouble).
$configs = @('--config', '..\..\installer\tauri.conf.json')
if ($Version) {
    if ($Version -notmatch '^\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$') { throw "Bad version '$Version'." }
    $vf = Join-Path $RepoRoot 'target\installer\version.json'
    New-Item -ItemType Directory -Path (Split-Path -Parent $vf) -Force | Out-Null
    [IO.File]::WriteAllText($vf, "{`"version`":`"$Version`"}", (New-Object System.Text.UTF8Encoding($false)))
    $configs += @('--config', $vf)
}
# tauri-cli finds tauri.conf.json from the current folder.
Invoke-Step 'cargo tauri build' { Push-Location apps\tray; try { cargo tauri build @configs } finally { Pop-Location } }
Invoke-Step 'check-crt' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\check-crt.ps1 target\release\Vetro.exe target\release\vetro-engine.exe }

Get-ChildItem 'target\release\bundle\nsis\*-setup.exe' | ForEach-Object { Write-Host "Installer: $($_.FullName) ($([math]::Round($_.Length / 1MB, 1)) MB)" }
