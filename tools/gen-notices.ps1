<#
.SYNOPSIS
  Writes the installer's THIRD-PARTY-NOTICES.md: the VDD notice, the licence text of every Rust crate that ships in Vetro.exe or vetro-engine.exe, and the FFmpeg notices (exact build, source directions, external libraries and their licences).

.DESCRIPTION
  - Crates: `cargo metadata --locked` for the Windows target, walked from vetro-engine and vetro-tray over normal
    dependencies only (dev and build dependencies are not shipped). For each crate the licence files packaged in its
    source (LICENSE*, COPYING*, UNLICENSE*, NOTICE*) are embedded; crates with identical texts share one copy.
    A crate with no licence file is listed with its SPDX expression and repository (a warning is printed).
  - The VDD section comes from installer/notices-header.md.
  - The FFmpeg sections are built from the pinned build (tag and file name read from tools/fetch-ffmpeg.ps1, the configure line from
    `ffmpeg.exe -version`, the same executable fetch-ffmpeg.ps1 already runs): where to get the exact source (written offer, LGPLv3
    through GPLv3 section 6(d)), every external library enabled in that configure line with its licence (table
    installer/ffmpeg-libs.json, texts in installer/licenses/ from tools/fetch-dep-licenses.ps1), the GPLv3 text and FFmpeg's own LGPLv3 text.
    The script stops if the configure line has --enable-gpl or --enable-nonfree, or enables a library the table does not know
    (a pin bump then forces a review of the table), or enables a library flagged "gpl": true in the table (GPL-only code cannot
    be combined with the LGPLv3 FFmpeg in something we distribute) unless -AllowGplDeps is given.
  - A missing file stops the script (tools/fetch-ffmpeg.ps1 must have run).
  - Needs the crate sources in the cargo registry (cargo downloads them if absent). No administrator rights, nothing installed.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\gen-notices.ps1
#>
[CmdletBinding()]
param(
    [string]$Out = '',
    # Lets the build go on although a library flagged "gpl" in installer/ffmpeg-libs.json is in the FFmpeg build.
    # For CI/PR builds only; a release must not pass it (tools/build-installer.ps1 passes it when there is no -Version).
    [switch]$AllowGplDeps
)

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $RepoRoot 'target\installer\THIRD-PARTY-NOTICES.md' }
$Header   = Join-Path $RepoRoot 'installer\notices-header.md'
$FfmpegDir = Join-Path $RepoRoot 'third_party\ffmpeg'
$FfmpegLicense = Join-Path $FfmpegDir 'LICENSE.txt'
$FfmpegExe = Join-Path $FfmpegDir 'bin\ffmpeg.exe'
$LibsJson = Join-Path $RepoRoot 'installer\ffmpeg-libs.json'
$LicDir = Join-Path $RepoRoot 'installer\licenses'
foreach ($f in $Header, $FfmpegLicense, $FfmpegExe, $LibsJson, (Join-Path $LicDir 'GPL-3.0.txt')) {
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

# ---- FFmpeg: exact build, source directions, external libraries ----
function Get-Pin([string]$Name) {
    $m = [regex]::Match([IO.File]::ReadAllText((Join-Path $RepoRoot 'tools\fetch-ffmpeg.ps1')), ('(?m)^\$' + $Name + "\s*=\s*'([^']+)'"))
    if (-not $m.Success) { throw "Pin `$$Name not found in tools\fetch-ffmpeg.ps1" }
    $m.Groups[1].Value
}
function Read-Text([string]$Path) { ([IO.File]::ReadAllText($Path) -replace "`r`n", "`n").Trim() }

$ffTag = Get-Pin 'Tag'
$ffAsset = Get-Pin 'Asset'
$ffCommit = [regex]::Match($ffAsset, '-g([0-9a-f]{7,})-').Groups[1].Value
if (-not $ffCommit) { throw "No FFmpeg commit in the asset name $ffAsset" }
$verOut = (& $FfmpegExe -hide_banner -version | Out-String)
if ($LASTEXITCODE -ne 0) { throw 'ffmpeg -version failed' }
$ffVersion = ($verOut -split "`n")[0].Trim()
$ffConf = [regex]::Match($verOut, '(?m)^configuration:\s*(.*)$').Groups[1].Value.Trim()
if (-not $ffConf) { throw 'No configuration line in ffmpeg -version' }
if ($ffConf -match '--enable-(gpl|nonfree)\b') { throw 'This FFmpeg build is GPL or nonfree: not shippable under ADR-0014.' }

$libs = Get-Content -Raw $LibsJson | ConvertFrom-Json
$notLibs = 'version3', 'shared', 'pthreads', 'cuda-llvm', 'schannel'   # build options, Windows' own TLS
$enabled = @([regex]::Matches($ffConf, '--enable-([A-Za-z0-9_-]+)') | ForEach-Object { $_.Groups[1].Value } | Where-Object { $_ -notin $notLibs } | Sort-Object -Unique)
$unknown = @($enabled | Where-Object { -not $libs.PSObject.Properties[$_] })
if ($unknown) { throw "Libraries enabled in the FFmpeg build but missing from installer/ffmpeg-libs.json: $($unknown -join ', ')" }
$gplLibs = @($enabled | Where-Object { $libs.$_.gpl })
if ($gplLibs) {
    $msg = "GPL-only code in the FFmpeg build ($($gplLibs -join ', ')): not shippable under ADR-0014 (see issue #67, minimal LGPL FFmpeg build)."
    if ($AllowGplDeps) { Write-Warning "$msg Allowed for this non-release build (-AllowGplDeps)." } else { throw "$msg A release build must not contain it." }
}

$ff = New-Object System.Text.StringBuilder
[void]$ff.Append(@"

## FFmpeg (LGPL-3.0-or-later build)

``avutil-60.dll``, ``avcodec-62.dll`` and ``swresample-6.dll`` in the install folder are unmodified FFmpeg libraries, taken from this
build (pinned, with its SHA-256, in ``tools/fetch-ffmpeg.ps1``):

- **$ffVersion**
- file: ``$ffAsset`` from the FFmpeg-Builds release ``$ffTag``
- configured with ``--enable-version3`` and without ``--enable-gpl`` or ``--enable-nonfree`` (so FFmpeg itself is LGPL-3.0-or-later)

Vetro loads these DLLs at run time as separate files; you can replace them with another compatible FFmpeg build (same major versions:
avutil 60, avcodec 62, swresample 6) by putting your DLLs in the same folder.

### Source code (written offer)

As required by the LGPL-3.0 (through GPL-3.0 section 6(d)), the Corresponding Source of these libraries is available from the places
below, for as long as this version of Vetro is distributed and at least three years after. These are the directions; nothing has to be requested:

- FFmpeg source at the exact commit ``$ffCommit``: <https://github.com/FFmpeg/FFmpeg/commit/$ffCommit> (archive: <https://github.com/FFmpeg/FFmpeg/archive/$ffCommit.tar.gz>)
- The scripts that built the binary, including the pinned source and version of every external library below, at the release tag:
  <https://github.com/FFmpeg-Builds/FFmpeg-Builds/tree/$ffTag> (build scripts and patches), release page <https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/tag/$ffTag>
- The source of each external library is at the URL given for it below.
- Questions or a copy on request: open an issue at <https://github.com/FerdinandoConte/vetro/issues>.

### External libraries enabled in this build

**Not the full closure:** the table is the libraries named in the build's configure line (``ffmpeg -version``) only. What they pull in statically
(librsvg with cairo, pango, glib, pixman, libpng and vendored Rust crates; rav1e's crates; the Rust standard library) is not listed yet. That is tracked on
issue #67 and blocks any release. FFmpeg's shared build links the libraries below statically into its
DLLs; the three DLLs we ship contain the codec, resampling and hardware-API ones (avformat, avfilter and avdevice, which hold the others,
are not shipped), but the full list is given because the DLLs come from this one build. The licence is our reading of each project's own licence
file; the full text, with the project's copyright lines, is in the section "Licence texts of the FFmpeg libraries".

| Library | Licence | Source |
|---|---|---|
"@)
foreach ($k in $enabled) {
    $l = $libs.$k
    [void]$ff.Append("| $($l.name) (``$k``) | $($l.license) | <$($l.url)> |`n")
}
[void]$ff.Append("`nConfigure line:`n`n~~~~text`n$ffConf`n~~~~`n")

# Licence texts: per library (identical texts shared), plus the patent grants that go with the AOMedia codecs.
$ffGroups = @{}
foreach ($k in $enabled) {
    $l = $libs.$k
    $f = Join-Path $LicDir "ffmpeg-deps\$k.txt"
    $text = if (Test-Path $f) { Read-Text $f }
    elseif ($l.see -eq 'LGPL-3.0') { "Licence: $($l.license).`nThe full text of the GNU Lesser General Public License, version 3 is the section `"GNU Lesser General Public License, version 3`" below; the GNU General Public License, version 2 alternative is at https://www.gnu.org/licenses/old-licenses/gpl-2.0.txt. Copyright: the Free Software Foundation (see $($l.url))." }
    elseif ($l.see) { "Licence: $($l.license).`nThe full text of this licence is reproduced above/below under $($libs.($l.see).name) (same licence). Copyright: see $($l.url)." }
    else { "(Licence text not bundled: see $($l.url). Licence: $($l.license).)" }
    $pf = Join-Path $LicDir "ffmpeg-deps\$k-patents.txt"
    if (Test-Path $pf) { $text += "`n`n--- Patent grant ---`n`n" + (Read-Text $pf) }
    if (-not $ffGroups.ContainsKey($text)) { $ffGroups[$text] = New-Object 'System.Collections.Generic.List[string]' }
    $ffGroups[$text].Add("$($l.name) ($($l.license))")
}
[void]$ff.Append("`n### Licence texts of the FFmpeg libraries`n")
foreach ($g in ($ffGroups.GetEnumerator() | Sort-Object { $_.Value[0] })) {
    [void]$ff.Append("`n#### " + (($g.Value | Sort-Object -Unique) -join '; ') + "`n`n~~~~text`n" + $g.Key + "`n~~~~`n")
}
[void]$ff.Append("`n### GNU General Public License, version 3`n`nThe LGPL-3.0 below is supplemented by this licence (its section 6(d) is the basis of the source directions above).`n`n~~~~text`n" + (Read-Text (Join-Path $LicDir 'GPL-3.0.txt')) + "`n~~~~`n")
[void]$ff.Append("`n### GNU Lesser General Public License, version 3 (FFmpeg's licence file)`n`n~~~~text`n" + (Read-Text $FfmpegLicense) + "`n~~~~`n")

[void]$sb.Append($ff.ToString())
New-Item -ItemType Directory -Path (Split-Path -Parent $Out) -Force | Out-Null
[IO.File]::WriteAllText($Out, $sb.ToString(), (New-Object System.Text.UTF8Encoding($false)))
Write-Host "Wrote $Out ($count crates, $($groups.Count) distinct licence texts, $($noFile.Count) without a file)."
