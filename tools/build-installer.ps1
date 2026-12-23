<#
.SYNOPSIS
  Builds the unsigned per-user NSIS installer (Vetro.exe + vetro-engine.exe + FFmpeg DLLs + VDD files + third-party notices).

.DESCRIPTION
  1. tools/fetch-tauri-cli.ps1, fetch-ffmpeg.ps1 and fetch-vdd.ps1 (pinned, SHA-256 checked, skipped when already there)
  2. tools/gen-notices.ps1 (target/installer/THIRD-PARTY-NOTICES.md), which refuses an FFmpeg build with GPL or uncovered code
  3. cargo build --release -p vetro-engine
  4. cargo tauri build with the pinned tauri-cli (never the one on PATH, so CI and your PC build the same way)
  0. refuses a non-MSVC Rust toolchain (the GNU tray cannot start: WebView2Loader.dll is not bundled)
  5. tools/check-crt.ps1 on both executables and the FFmpeg DLLs (imports only Windows DLLs and bundled ones: no dynamic Visual C++
     or C++ runtime, no loose DLL)
  The result is target/release/bundle/nsis/Vetro_<version>_x64-setup.exe. It is NOT signed (Windows SmartScreen warns).
  6. reads the version metadata back from both executables and the installer: product name, and the version in Cargo.toml
     (the one place it is written)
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

# The installer must be built with the MSVC toolchain: a GNU build of the tray imports WebView2Loader.dll at load time and
# the bundler does not ship it, so the installed Vetro.exe would not start.
if ((& rustc -vV | Out-String) -notmatch 'host: \S*-msvc') {
    throw ("This PC's active Rust toolchain is not MSVC (rustc -vV). Build with the MSVC one: set RUSTUP_TOOLCHAIN to stable-x86_64-pc-windows-msvc " +
        "(`$env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'`) and run this script again. That toolchain comes from " +
        "'rustup toolchain install stable-x86_64-pc-windows-msvc' and needs the Visual Studio Build Tools (C++ workload); installing them is an owner step (CLAUDE.md).")
}

Invoke-Step 'fetch-tauri-cli' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-tauri-cli.ps1 }
$env:PATH = (Join-Path $RepoRoot 'third_party\tauri-cli') + ';' + $env:PATH
Invoke-Step 'fetch-ffmpeg' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-ffmpeg.ps1 }
Invoke-Step 'fetch-vdd' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-vdd.ps1 }
# Also the FFmpeg closure and GPL gate (tools/ffmpeg/check-closure.ps1): fails on anything linked that the notices do not cover.
Invoke-Step 'gen-notices' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\gen-notices.ps1 }
Invoke-Step 'cargo build engine' { cargo build --release -p vetro-engine }

# The bundle overlay. No version there or in tauri.conf.json: tauri takes Cargo's, as the engine's build.rs does.
$configs = @('--config', '..\..\installer\tauri.conf.json')
# tauri-cli finds tauri.conf.json from the current folder.
Invoke-Step 'cargo tauri build' { Push-Location apps\tray; try { cargo tauri build @configs } finally { Pop-Location } }
# The DLLs the installer puts next to the exes (destinations in the bundle overlay) may be imported; everything else must be Windows' own.
$bundledDlls = ((Get-Content -Raw installer\tauri.conf.json | ConvertFrom-Json).bundle.resources.PSObject.Properties.Value | Where-Object { $_ -like '*.dll' }) -join ','
Invoke-Step 'check-crt' { powershell -NoProfile -ExecutionPolicy Bypass -File tools\check-crt.ps1 -Bundled $bundledDlls target\release\Vetro.exe target\release\vetro-engine.exe third_party\ffmpeg\bin\avutil-60.dll third_party\ffmpeg\bin\avcodec-62.dll }

# SignPath's metadata rule (issue #29): one product name, and Cargo's version, on everything that would be signed.
$pkg = (& cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).packages | Where-Object { $_.name -eq 'vetro-engine' }
$want = @{ ProductName = 'Vetro'; ProductVersion = $pkg.version; FileVersion = $pkg.version; CompanyName = $pkg.authors[0]; LegalCopyright = $pkg.authors[0] }
$setup = "target\release\bundle\nsis\Vetro_$($pkg.version)_x64-setup.exe"
foreach ($file in 'target\release\Vetro.exe', 'target\release\vetro-engine.exe', $setup) {
    $info = (Get-Item -LiteralPath $file).VersionInfo
    # NSIS writes no company name into the installer: SignPath asks for product name and version.
    $fields = if ($file -eq $setup) { 'ProductName', 'ProductVersion' } else { @($want.Keys) }
    foreach ($f in $fields) {
        if ($info.$f -cne $want[$f]) { throw "$file has $f '$($info.$f)', expected '$($want[$f])'." }
    }
    if (-not $info.FileDescription) { throw "$file has no FileDescription." }
    Write-Host "Version metadata OK: $file ($($info.ProductName) $($info.ProductVersion), '$($info.FileDescription)')"
}

Get-ChildItem 'target\release\bundle\nsis\*-setup.exe' | ForEach-Object { Write-Host "Installer: $($_.FullName) ($([math]::Round($_.Length / 1MB, 1)) MB)" }
