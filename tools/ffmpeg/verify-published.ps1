<#
.SYNOPSIS
  Checks a folder of published FFmpeg files (the "vetro-ffmpeg" artifact, or what goes into the ffmpeg-* release) against the pins.

.DESCRIPTION
  Fails unless all of these hold:
  - the zip $Asset is there and its SHA-256 is $Sha256, both pinned in tools/fetch-ffmpeg.ps1;
  - the four source archives (FFmpeg, the VPL dispatcher, nv-codec-headers, AMF headers) are there and each has the SHA-256
    pinned for it in tools/ffmpeg/build.sh;
  - the folder holds exactly those five files and SHA256SUMS, nothing else;
  - SHA256SUMS lists each of the five exactly once, with its SHA-256 (names and hashes compared case-sensitively).
  The pins are read from the checked-out repository, never from the folder. Used by .github/workflows/ffmpeg.yml (also on a
  cache hit) and by tools/fetch-ffmpeg.ps1 -From. Works in Windows PowerShell 5.1 and pwsh.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\ffmpeg\verify-published.ps1 -Dir $env:TEMP\vetro-ffmpeg-8.1.4-1
#>
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Dir)

$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
function Get-Sha([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }
function Get-Match([string]$Text, [string]$Pattern, [string]$What) {
    $m = [regex]::Match($Text, $Pattern)
    if (-not $m.Success) { throw "No pin for $What." }
    $m.Groups[1].Value
}

$fetch = [IO.File]::ReadAllText((Join-Path $Root 'tools/fetch-ffmpeg.ps1'))
$recipe = [IO.File]::ReadAllText((Join-Path $Root 'tools/ffmpeg/build.sh'))
$pins = [ordered]@{}
$pins[(Get-Match $fetch "(?m)^\`$Asset\s*=\s*'([^']+)'" 'the zip name in tools/fetch-ffmpeg.ps1')] =
    Get-Match $fetch "(?m)^\`$Sha256\s*=\s*'([0-9a-f]{64})'" 'the zip in tools/fetch-ffmpeg.ps1'
$version = Get-Match $recipe '(?m)^FFMPEG_VERSION=(\S+)\r?$' 'FFMPEG_VERSION in tools/ffmpeg/build.sh'
foreach ($name in 'ffmpeg-$FFMPEG_VERSION.tar.xz', 'libvpl.tar.gz', 'nv-codec-headers.tar.gz', 'amf-headers.tar.gz') {
    $pins[$name.Replace('$FFMPEG_VERSION', $version)] =
        Get-Match $recipe ('(?m)^' + [regex]::Escape($name) + '\|\S+\|([0-9a-f]{64})\r?$') "$name in tools/ffmpeg/build.sh"
}

# Exactly the pinned files and SHA256SUMS: anything else would be published or trusted without a pin.
$expected = @($pins.Keys) + 'SHA256SUMS'
$extra = @(Get-ChildItem -LiteralPath $Dir -Force | Where-Object { $expected -cnotcontains $_.Name } | ForEach-Object Name)
if ($extra.Count) { throw "$Dir holds files that are not pinned: $($extra -join ', '). Use a folder with only the published files." }

foreach ($name in $pins.Keys) {
    $path = Join-Path $Dir $name
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "$name is missing from $Dir." }
    $got = Get-Sha $path
    if ($got -ne $pins[$name]) { throw "$name is $got; the pin is $($pins[$name]). Not the pinned file: do not publish or install it." }
}

$sumsPath = Join-Path $Dir 'SHA256SUMS'
if (-not (Test-Path -LiteralPath $sumsPath -PathType Leaf)) { throw "SHA256SUMS is missing from $Dir." }
$sums = @(Get-Content -LiteralPath $sumsPath | Where-Object { $_.Trim() })
$files = @(Get-ChildItem -LiteralPath $Dir -File | Where-Object Name -ne 'SHA256SUMS')
foreach ($file in $files) {
    $line = @($sums | Where-Object { $_ -cmatch ('^[0-9a-f]{64} [ *]' + [regex]::Escape($file.Name) + '$') })
    if ($line.Count -ne 1 -or $line[0].Substring(0, 64) -cne (Get-Sha $file.FullName)) {
        throw "SHA256SUMS does not list $($file.Name) once with its SHA-256."
    }
}
if ($sums.Count -ne $files.Count) { throw "SHA256SUMS has $($sums.Count) lines for $($files.Count) files." }

Write-Host "Published FFmpeg files match the pins: $(($pins.Keys) -join ', '), and SHA256SUMS covers all $($files.Count) files."
