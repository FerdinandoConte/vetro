<#
.SYNOPSIS
  Builds the unsigned per-user NSIS installer (Vetro.exe + vetro-engine.exe + FFmpeg DLLs + VDD files + third-party notices).

.DESCRIPTION
  1. tools/fetch-ffmpeg.ps1 and tools/fetch-vdd.ps1 (pinned, SHA-256 checked, skipped when already there)
  2. tools/gen-notices.ps1 (target/installer/THIRD-PARTY-NOTICES.md)
  3. cargo build --release -p vetro-engine
  4. cargo tauri build (tauri-cli from PATH, else the pinned download of tools/fetch-tauri-cli.ps1)
  The result is target/release/bundle/nsis/Vetro_<version>_x64-setup.exe. It is NOT signed (Windows SmartScreen warns).
  Nothing is installed or run; no administrator rights. Run it only when the PC is idle (CLAUDE.md, machine etiquette).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\build-installer.ps1
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

function Invoke-Step([string]$Name, [scriptblock]$Block) {
    Write-Host "== $Name"
    & $Block
    if ($LASTEXITCODE -ne 0) { throw "$Name failed with exit code $LASTEXITCODE" }
}

# `cargo tauri` is the tauri-cli; when it is not installed, use the pinned, checksum-verified download.
if (-not (Get-Command cargo-tauri -ErrorAction SilentlyContinue)) {
    Invoke-Step 'fetch-tauri-cli' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-tauri-cli.ps1 }
    $env:PATH = (Join-Path $RepoRoot 'third_party\tauri-cli') + ';' + $env:PATH
}
Invoke-Step 'fetch-ffmpeg' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-ffmpeg.ps1 }
Invoke-Step 'fetch-vdd' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-vdd.ps1 }
Invoke-Step 'gen-notices' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\gen-notices.ps1 }
Invoke-Step 'cargo build engine' { cargo build --release -p vetro-engine }
# tauri-cli finds tauri.conf.json from the current folder.
Invoke-Step 'cargo tauri build' { Push-Location apps\tray; try { cargo tauri build --config ..\..\installer\tauri.conf.json } finally { Pop-Location } }

Get-ChildItem 'target\release\bundle\nsis\*-setup.exe' | ForEach-Object { Write-Host "Installer: $($_.FullName) ($([math]::Round($_.Length / 1MB, 1)) MB)" }
