<#
.SYNOPSIS
  Writes the installer's THIRD-PARTY-NOTICES.md: the VDD notice, the licence text of every Rust crate that ships in Vetro.exe or
  vetro-engine.exe, and the FFmpeg notices (exact build, source directions, every component linked into the FFmpeg DLLs with its licence).

.DESCRIPTION
  - Crates: `cargo metadata --locked` for the Windows target, walked from vetro-engine and vetro-tray over normal
    dependencies only (dev and build dependencies are not shipped). For each crate the licence files packaged in its
    source (LICENSE*, COPYING*, UNLICENSE*, NOTICE*) are embedded; crates with identical texts share one copy.
    A crate with no licence file is listed with its SPDX expression and repository (a warning is printed).
  - The VDD section comes from installer/notices-header.md.
  - The FFmpeg sections come from the installed pinned build (third_party/ffmpeg, tools/fetch-ffmpeg.ps1): its BUILDINFO.txt
    (version, configure line, pinned sources), the closure and GPL gate tools/ffmpeg/check-closure.ps1 (every object and
    archive member linked into the DLLs must be covered by installer/ffmpeg-libs.json, nothing GPL, no stray library strings in
    the DLLs), and the licence texts the build copied from its own pinned sources (licenses/<component>.txt).
    The script stops if the configure line has --enable-gpl or --enable-nonfree, or if the gate fails.
  - A missing file stops the script (tools/fetch-ffmpeg.ps1 must have run).
  - Needs the crate sources in the cargo registry (cargo downloads them if absent). No administrator rights, nothing installed.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\gen-notices.ps1
#>
[CmdletBinding()]
param([string]$Out = '')

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $RepoRoot 'target\installer\THIRD-PARTY-NOTICES.md' }
$Header   = Join-Path $RepoRoot 'installer\notices-header.md'
$FfmpegDir = Join-Path $RepoRoot 'third_party\ffmpeg'
$BuildInfo = Join-Path $FfmpegDir 'BUILDINFO.txt'
$LibsJson = Join-Path $RepoRoot 'installer\ffmpeg-libs.json'
foreach ($f in $Header, $BuildInfo, $LibsJson) {
    if (-not (Test-Path $f)) { throw "Missing $f (run tools\fetch-ffmpeg.ps1 first for the FFmpeg build)." }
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

# ---- FFmpeg: exact build, source directions, every linked component ----
function Get-Pin([string]$Name) {
    $m = [regex]::Match([IO.File]::ReadAllText((Join-Path $RepoRoot 'tools\fetch-ffmpeg.ps1')), ('(?m)^\$' + $Name + "\s*=\s*'([^']+)'"))
    if (-not $m.Success) { throw "Pin `$$Name not found in tools\fetch-ffmpeg.ps1" }
    $m.Groups[1].Value
}
function Read-Text([string]$Path) { ([IO.File]::ReadAllText($Path) -replace "`r`n", "`n").Trim() }

$ffRelease = Get-Pin 'Release'
$ffAsset = Get-Pin 'Asset'
$info = Read-Text $BuildInfo
$ffVersion = [regex]::Match($info, '(?m)^version:\s*(\S+)').Groups[1].Value
$ffConf = [regex]::Match($info, '(?m)^configuration:\s*(.*)$').Groups[1].Value.Trim()
$ffSource = [regex]::Match($info, '(?m)^\s*(ffmpeg-[0-9.]+\.tar\.xz)\|(\S+)\|([0-9a-f]{64})$')
if (-not $ffVersion -or -not $ffConf -or -not $ffSource.Success) { throw "BUILDINFO.txt lacks the version, configure line or FFmpeg source pin." }
# The other source archives published next to the zip (tools/ffmpeg/build.sh), with their pins.
$others = foreach ($n in 'libvpl.tar.gz', 'nv-codec-headers.tar.gz', 'amf-headers.tar.gz') {
    $m = [regex]::Match($info, '(?m)^\s*' + [regex]::Escape($n) + '\|(\S+)\|([0-9a-f]{64})$')
    if (-not $m.Success) { throw "BUILDINFO.txt lacks the pin of $n." }
    "``$n`` (SHA-256 ``$($m.Groups[2].Value)``, also at <$($m.Groups[1].Value)>)"
}
if ($ffConf -match '--enable-(gpl|nonfree)\b') { throw 'This FFmpeg build is GPL or nonfree: not shippable under ADR-0014.' }

# Fails on anything linked that the table does not cover, on GPL code, and on stray library strings in the DLLs.
$components = @(& (Join-Path $RepoRoot 'tools\ffmpeg\check-closure.ps1') -Dir $FfmpegDir)
$libs = Get-Content -Raw $LibsJson | ConvertFrom-Json
$repo = 'https://github.com/FerdinandoConte/vetro'

$ff = New-Object System.Text.StringBuilder
[void]$ff.Append(@"

## FFmpeg (LGPL-2.1-or-later)

``avutil-60.dll`` and ``avcodec-62.dll`` in the install folder are FFmpeg $ffVersion, built by the Vetro project from the unmodified
FFmpeg source with the recipe ``tools/ffmpeg/build.sh`` (file ``$ffAsset``, pinned with its SHA-256 in ``tools/fetch-ffmpeg.ps1``).
FFmpeg is configured without ``--enable-gpl``, ``--enable-nonfree`` and ``--enable-version3``, so these libraries are under the
GNU Lesser General Public License, version 2.1 or later. They contain only the hardware video encoders Vetro uses and FFmpeg's
own HEVC decoder.

Vetro loads these DLLs at run time as separate files; you can replace them with another compatible FFmpeg build (same major versions:
avutil 60, avcodec 62) by putting your DLLs in the same folder.

### Source code

The complete corresponding source of these libraries is offered from the same place as the libraries: the GitHub release
``$ffRelease`` of the Vetro repository, <$repo/releases/tag/$ffRelease>, holds the FFmpeg source archive ``$($ffSource.Groups[1].Value)``
(SHA-256 ``$($ffSource.Groups[3].Value)``, also at <$($ffSource.Groups[2].Value)>) next to the binary build, together with the source
archives of the other code compiled into the DLLs: the Intel VPL dispatcher $($others[0]), to which the build applies a one-line
change written in ``tools/ffmpeg/build.sh``; nv-codec-headers $($others[1]); and the AMF headers $($others[2]). The scripts that control
its compilation are ``tools/ffmpeg/build.sh`` at the commit the release ``$ffRelease`` was made from,
<$repo/blob/$ffRelease/tools/ffmpeg/build.sh>; every other input of the build is listed there with its version and SHA-256. Questions or a copy on request: open an issue at <$repo/issues>.

### What the FFmpeg DLLs contain

The table is complete: the build records every object file and library member the linker put into the two DLLs, and the installer
build fails if any of them is not covered by this table, if any of them is GPL, or if a DLL carries a string of a library outside it
(``tools/ffmpeg/check-closure.ps1``). The two hardware SDKs marked header-only are not linked as libraries; their headers are compiled
into FFmpeg's code and they load the GPU driver's own runtime at run time. The licence is our reading of each project's licence file;
the full text, with the project's copyright lines, is in "Licence texts of the FFmpeg DLLs" below.

| Component | Licence | Source |
|---|---|---|

"@)
foreach ($k in $components) {
    $l = $libs.$k
    [void]$ff.Append("| $($l.name) (``$k``) | $($l.license) | <$($l.url)> |`n")
}
[void]$ff.Append("`nConfigure line:`n`n~~~~text`n$ffConf`n~~~~`n")
[void]$ff.Append("`n### Licence texts of the FFmpeg DLLs`n")
foreach ($k in $components) {
    [void]$ff.Append("`n#### $($libs.$k.name) ($($libs.$k.license))`n`n~~~~text`n" + (Read-Text (Join-Path $FfmpegDir "licenses\$k.txt")) + "`n~~~~`n")
}

[void]$sb.Append($ff.ToString())
New-Item -ItemType Directory -Path (Split-Path -Parent $Out) -Force | Out-Null
[IO.File]::WriteAllText($Out, $sb.ToString(), (New-Object System.Text.UTF8Encoding($false)))
Write-Host "Wrote $Out ($count crates, $($groups.Count) distinct licence texts, $($noFile.Count) without a file; FFmpeg components: $($components -join ', '))."
