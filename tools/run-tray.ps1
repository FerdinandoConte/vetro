<#
.SYNOPSIS
  Builds the Vetro tray (debug) and starts it. Run it from anywhere; it works in the project folder.

.DESCRIPTION
  No administrator rights, nothing is installed. The engine is not started: start it yourself (docs/it/GUIDA.md).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-tray.ps1
#>
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path -Parent $PSScriptRoot)

cargo build -p vetro-tray
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

Start-Process 'target\debug\Vetro.exe'
