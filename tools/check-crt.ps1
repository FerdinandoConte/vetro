<#
.SYNOPSIS
  Fails if an executable imports the dynamic Visual C++ runtime (VCRUNTIME*, MSVCP*, MSVCR*, concrt*), which the
  per-user installer does not install.

.DESCRIPTION
  Looks for those DLL names in the file's bytes (they appear as plain ASCII in the import table). The universal CRT
  (api-ms-win-crt-*, ucrtbase.dll) is part of Windows 10 and later and is allowed. Reads files only.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\check-crt.ps1 target\release\Vetro.exe target\release\vetro-engine.exe
#>
[CmdletBinding()]
param([Parameter(Mandatory, ValueFromRemainingArguments)][string[]]$Path)

$ErrorActionPreference = 'Stop'
$bad = $false
foreach ($p in $Path) {
    $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes((Resolve-Path $p)))
    $hits = [regex]::Matches($text, '(?i)\b(vcruntime\d*(_\d+)?|msvcp\d+(_\d+)?|msvcr\d+|concrt\d+)\.dll') |
        ForEach-Object { $_.Value.ToLowerInvariant() } | Sort-Object -Unique
    if ($hits) {
        Write-Host "FAIL $p imports: $($hits -join ', ')"
        $bad = $true
    } else {
        Write-Host "ok   $p has no dynamic VC++ runtime import"
    }
}
if ($bad) { exit 1 }
