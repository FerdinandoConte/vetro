<#
.SYNOPSIS
  Downloads the pinned prebuilt tauri-cli (cargo-tauri.exe), checks its SHA-256 and unpacks it to third_party/tauri-cli/.

.DESCRIPTION
  - Pinned release and SHA-256 (fail closed: a mismatch deletes the download and stops). Nothing is installed system-wide,
    no administrator rights, nothing from the archive is executed here.
  - Used by CI and by tools/build-installer.ps1 when `cargo tauri` is not on PATH. It prints the folder to add to PATH.
  - To bump: pick a `tauri-cli-v<version>` release of tauri-apps/tauri, copy the SHA-256 of
    cargo-tauri-x86_64-pc-windows-msvc.zip from `gh api repos/tauri-apps/tauri/releases/tags/tauri-cli-v<version>` (field `digest`).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-tauri-cli.ps1
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

$Version = '2.12.6'
$Asset   = 'cargo-tauri-x86_64-pc-windows-msvc.zip'
$Sha256  = '39636fa68bc00f13dd610fb57688f292e93742978cc35395f2f1be7c540b88a1'
$Url     = "https://github.com/tauri-apps/tauri/releases/download/tauri-cli-v$Version/$Asset"

$Dest = Join-Path (Split-Path -Parent $PSScriptRoot) 'third_party\tauri-cli'
$Exe  = Join-Path $Dest 'cargo-tauri.exe'
$Pin  = Join-Path $Dest '.pin'

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$ProgressPreference = 'SilentlyContinue'

if (-not ((Test-Path $Exe) -and (Test-Path $Pin) -and ((Get-Content $Pin -Raw).Trim() -eq $Sha256))) {
    if (Test-Path $Dest) { Remove-Item -Recurse -Force $Dest }
    New-Item -ItemType Directory -Path $Dest | Out-Null
    $Zip = Join-Path $Dest $Asset
    Write-Host "Downloading $Asset ($Version) ..."
    Invoke-WebRequest -Uri $Url -OutFile $Zip -UseBasicParsing
    $Actual = (Get-FileHash -Algorithm SHA256 -Path $Zip).Hash.ToLowerInvariant()
    if ($Actual -ne $Sha256) {
        Remove-Item -Recurse -Force $Dest
        throw "SHA-256 mismatch for $Asset. Expected $Sha256, got $Actual. Download deleted."
    }
    Expand-Archive -Path $Zip -DestinationPath $Dest
    Remove-Item -Force $Zip
    if (-not (Test-Path $Exe)) { throw "cargo-tauri.exe not found in the archive." }
    Set-Content -Path $Pin -Value $Sha256 -Encoding ascii
}
Write-Host "tauri-cli $Version in: $Dest"
