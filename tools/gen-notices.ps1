<#
.SYNOPSIS
  Writes the installer's THIRD-PARTY-NOTICES.md: FFmpeg and VDD notices, the licence text of every Rust crate that ships in Vetro.exe or vetro-engine.exe, and FFmpeg's own licence text.

.DESCRIPTION
  - Crates: `cargo metadata --locked` for the Windows target, walked from vetro-engine and vetro-tray over normal
    dependencies only (dev and build dependencies are not shipped). For each crate the licence files packaged in its
    source (LICENSE*, COPYING*, UNLICENSE*, NOTICE*) are embedded; crates with identical texts share one copy.
    A crate with no licence file is listed with its SPDX expression and repository (a warning is printed).
  - FFmpeg and VDD sections come from installer/notices-header.md; FFmpeg's licence text from third_party/ffmpeg/LICENSE.txt
    (tools/fetch-ffmpeg.ps1 must have run). A missing file stops the script.
  - Needs the crate sources in the cargo registry (cargo downloads them if absent). No administrator rights, nothing installed.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\gen-notices.ps1
#>
[CmdletBinding()]
param(
    [string]$Out = ''
)

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $RepoRoot 'target\installer\THIRD-PARTY-NOTICES.md' }
$Header   = Join-Path $RepoRoot 'installer\notices-header.md'
$FfmpegLicense = Join-Path $RepoRoot 'third_party\ffmpeg\LICENSE.txt'
foreach ($f in $Header, $FfmpegLicense) {
    if (-not (Test-Path $f)) { throw "Missing $f (run tools\fetch-ffmpeg.ps1 first for FFmpeg's licence)." }
}

Push-Location $RepoRoot
try {
    $json = (& cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc | Out-String)
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed with exit code $LASTEXITCODE" }
} finally { Pop-Location }
$meta = $json | ConvertFrom-Json

$pkgs = @{}
foreach ($p in $meta.packages) { $pkgs[$p.id] = $p }
$nodes = @{}
foreach ($n in $meta.resolve.nodes) { $nodes[$n.id] = $n }

# Walk normal dependencies from the two shipped executables.
$seen = New-Object 'System.Collections.Generic.HashSet[string]'
$todo = New-Object 'System.Collections.Generic.Queue[string]'
foreach ($p in $meta.packages) {
    if ($p.name -in 'vetro-engine', 'vetro-tray' -and -not $p.source) { $todo.Enqueue($p.id) }
}
if ($todo.Count -ne 2) { throw "Expected vetro-engine and vetro-tray in the workspace, found $($todo.Count)." }
while ($todo.Count -gt 0) {
    $id = $todo.Dequeue()
    if (-not $seen.Add($id)) { continue }
    foreach ($d in $nodes[$id].deps) {
        if (@($d.dep_kinds | Where-Object { $null -eq $_.kind }).Count -gt 0) { $todo.Enqueue($d.pkg) }
    }
}

$groups = @{}      # normalized text -> list of "name version (license)"
$noFile = @()
$count = 0
foreach ($id in ($seen | Sort-Object)) {
    $p = $pkgs[$id]
    if (-not $p.source) { continue }   # Vetro's own crates: covered by the repository licence
    $count++
    $label = "$($p.name) $($p.version) ($($p.license))"
    $dir = Split-Path -Parent $p.manifest_path
    $files = @(Get-ChildItem -LiteralPath $dir -File | Where-Object { $_.Name -match '^(LICEN[CS]E|COPYING|UNLICENSE|NOTICE)' } | Sort-Object Name)
    if ($files.Count -eq 0) {
        $noFile += "- $label - $($p.repository)"
        Write-Warning "No licence file packaged for $label"
        continue
    }
    foreach ($f in $files) {
        $text = ([IO.File]::ReadAllText($f.FullName) -replace "`r`n", "`n").Trim()
        if (-not $groups.ContainsKey($text)) { $groups[$text] = New-Object 'System.Collections.Generic.List[string]' }
        if (-not $groups[$text].Contains($label)) { $groups[$text].Add($label) }
    }
}

$sb = New-Object System.Text.StringBuilder
[void]$sb.Append(([IO.File]::ReadAllText($Header) -replace "`r`n", "`n"))
[void]$sb.Append("`n## Rust crates ($count)`n`nThe crates below are compiled into Vetro.exe and vetro-engine.exe. Crates that share a licence text are listed together.`n")
$n = 0
foreach ($g in ($groups.GetEnumerator() | Sort-Object { $_.Value[0] })) {
    $n++
    [void]$sb.Append("`n### Licence text $n`n`nUsed by: " + (($g.Value | Sort-Object) -join '; ') + "`n`n~~~~text`n" + $g.Key + "`n~~~~`n")
}
if ($noFile.Count -gt 0) {
    [void]$sb.Append("`n### Crates without a packaged licence file`n`nLicence as declared in the crate's manifest; the text is in its repository.`n`n" + ($noFile -join "`n") + "`n")
}
[void]$sb.Append("`n## FFmpeg licence text`n`n~~~~text`n" + (([IO.File]::ReadAllText($FfmpegLicense) -replace "`r`n", "`n").Trim()) + "`n~~~~`n")

New-Item -ItemType Directory -Path (Split-Path -Parent $Out) -Force | Out-Null
[IO.File]::WriteAllText($Out, $sb.ToString(), (New-Object System.Text.UTF8Encoding($false)))
Write-Host "Wrote $Out ($count crates, $($groups.Count) distinct licence texts, $($noFile.Count) without a file)."
