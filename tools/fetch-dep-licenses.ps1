<#
.SYNOPSIS
  Refreshes the licence texts of the libraries built into the pinned FFmpeg (installer/licenses/), from each project's GitHub repository.

.DESCRIPTION
  Maintainer tool, run when the FFmpeg pin in tools/fetch-ffmpeg.ps1 changes (together with installer/ffmpeg-libs.json).
  Needs the GitHub CLI (`gh`), logged in. For every entry of installer/ffmpeg-libs.json with a "repo", writes the licence file
  GitHub reports for it to installer/licenses/ffmpeg-deps/<key>.txt; entries without a GitHub repo are listed (their text
  is cited by URL in the notices). Also writes installer/licenses/GPL-3.0.txt from FFmpeg's COPYING.GPLv3 at the pinned FFmpeg commit.
  Files for entries without a GitHub licence endpoint (libaom, librist, libssh, libbluray, lame, soxr, fontconfig, opencore-amr, ffnvcodec, the *-patents.txt grants)
  were fetched by hand from the URLs in the table (ffnvcodec: the MIT header of include/ffnvcodec/dynlink_loader.h at the commit FFmpeg-Builds pins);
  this script never overwrites them. Review the diff by hand: the licence of each library must still match the "license" field of the table.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-dep-licenses.ps1
#>
[CmdletBinding()]
param([string]$FfmpegCommit = '8dca1586f4')

$ErrorActionPreference = 'Stop'
$Root = Split-Path -Parent $PSScriptRoot
$Dir = Join-Path $Root 'installer\licenses'
New-Item -ItemType Directory -Path (Join-Path $Dir 'ffmpeg-deps') -Force | Out-Null

function Save-Content([string]$ApiPath, [string]$Dest) {
    $b64 = (& gh api $ApiPath --jq .content | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or -not $b64) { return $false }
    [IO.File]::WriteAllBytes($Dest, [Convert]::FromBase64String(($b64 -replace '\s', '')))
    return $true
}

if (-not (Save-Content "repos/FFmpeg/FFmpeg/contents/COPYING.GPLv3?ref=$FfmpegCommit" (Join-Path $Dir 'GPL-3.0.txt'))) { throw 'COPYING.GPLv3 not fetched' }

$libs = Get-Content -Raw (Join-Path $Root 'installer\ffmpeg-libs.json') | ConvertFrom-Json
$missing = @()
foreach ($k in $libs.PSObject.Properties.Name) {
    $repo = $libs.$k.repo
    $ok = $false
    if ($repo) { $ok = Save-Content "repos/$repo/license" (Join-Path $Dir "ffmpeg-deps\$k.txt") }
    if (-not $ok) { $missing += $k }
}
Write-Host "No licence file fetched for: $($missing -join ', ') (cited by URL in the notices)"
