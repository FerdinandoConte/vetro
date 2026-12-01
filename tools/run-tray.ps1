<#
.SYNOPSIS
  Builds the Vetro tray (debug) and starts it. Run it from anywhere; it works in the project folder.

.DESCRIPTION
  With the GNU Windows toolchain (the one on the owner's laptop) the tray needs WebView2Loader.dll next to
  Vetro.exe; the MSVC toolchain links it in and this step finds nothing to copy. No administrator rights,
  nothing is installed. The engine is not started: start it yourself (docs/it/GUIDA.md).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-tray.ps1
#>
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

cargo build -p vetro-tray
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

$dll = 'target\debug\WebView2Loader.dll'
if (-not (Test-Path $dll)) {
    $src = Get-ChildItem 'target\debug\build\webview2-com-sys*\*\out\x64\WebView2Loader.dll', 'target\debug\build\webview2-com-sys-*\out\x64\WebView2Loader.dll' -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if ($src) { Copy-Item $src.FullName $dll }
}

Start-Process 'target\debug\Vetro.exe'
