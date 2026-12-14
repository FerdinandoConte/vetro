<#
.SYNOPSIS
  Fails unless everything linked into the FFmpeg DLLs is covered by installer/ffmpeg-libs.json, none of it is GPL, and the DLLs carry
  no sign of code from anywhere else. Outputs the keys of the table entries in use (tools/gen-notices.ps1 lists them in the notices).

.DESCRIPTION
  Works on an unpacked build of tools/ffmpeg/build.sh (third_party/ffmpeg, or the build's staging folder). Windows PowerShell 5.1 and pwsh.
  - closure.txt has one line per object file or archive member the linker put into avutil-60.dll or avcodec-62.dll (from the linker
    maps). Each line must match the "match" pattern of an entry of the table; the first match wins, so specific entries come first.
    Entries without "match" are header-only SDKs, compiled into FFmpeg's own objects, and always in use.
  - The GPL gate runs on that full closure: an entry in use whose licence is GPL (not LGPL) or that is flagged "gpl": true fails.
    So does an entry in use without its licence text licenses/<key>.txt.
  - Every DLL in bin\ is scanned for strings that betray code the closure does not show: Rust crate paths (registry/src/, vendor/),
    Rust's standard library, version strings of the media, graphics and TLS libraries that general-purpose FFmpeg builds carry, and
    FFmpeg's own licence string of a GPL or nonfree build.
  Reads files only.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\ffmpeg\check-closure.ps1 -Dir third_party\ffmpeg
#>
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Dir)

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$table = Get-Content -Raw (Join-Path $RepoRoot 'installer/ffmpeg-libs.json') | ConvertFrom-Json
$entries = @($table.PSObject.Properties)

$count = @{}
$uncovered = @()
$lines = @(Get-Content (Join-Path $Dir 'closure.txt') | Where-Object { $_ })
if ($lines.Count -eq 0) { throw "$Dir\closure.txt is empty" }
foreach ($line in $lines) {
    $hit = $entries | Where-Object { $_.Value.match -and $line -match $_.Value.match } | Select-Object -First 1
    if ($hit) { $count[$hit.Name] = 1 + $count[$hit.Name] } else { $uncovered += $line }
}
# In table order: header-only entries and those that matched something.
$used = @($entries | Where-Object { -not $_.Value.match -or $count[$_.Name] } | ForEach-Object { $_.Name })
if ($uncovered) {
    throw ("Linked into the FFmpeg DLLs but not covered by installer/ffmpeg-libs.json (add it with its licence, or remove it from the build):`n  " + ($uncovered -join "`n  "))
}
$gpl = @($used | Where-Object { $table.$_.gpl -or $table.$_.license -cmatch '(?<!L)GPL' })
if ($gpl) { throw "GPL code in the FFmpeg DLLs ($($gpl -join ', ')): not shippable with the LGPL FFmpeg (ADR-0014, ADR-0018)." }
foreach ($k in $used) {
    if (-not (Test-Path (Join-Path $Dir "licenses/$k.txt"))) { throw "No licence text licenses/$k.txt in $Dir for $($table.$k.name)." }
}

# Case-sensitive literal markers. Codec and pixel-format names (vorbis, opus, vulkan, zlib, ...) are in every avcodec/avutil and are not markers.
$markers = @(
    'registry/src/', '/vendor/', '\vendor\', '.cargo', '/rustc/', 'RUST_BACKTRACE', 'rust_panic',
    ' deflate 1.', ' inflate 1.', 'libpng', 'cairo', 'pixman', 'pango', 'GLib', 'librsvg', 'rav1e', 'dav1d', 'libaom', 'x264 - core', 'x265',
    'libvpx', 'OpenH264', 'SVT-AV1', 'Kvazaar', 'vvenc', 'zvbi', 'libxml', 'FreeType', 'HarfBuzz', 'fribidi', 'fontconfig', 'libass',
    'OpenSSL', 'GnuTLS', 'mbed TLS', 'libssh', 'libsrt', 'libwebp', 'OpenJPEG', 'libjxl', 'libsoxr', 'libplacebo', 'shaderc', 'glslang',
    'Lavf', 'Lavfi', 'Lsws', 'Lswr', 'nonfree and unredistributable'
)
$bins = @(Get-ChildItem (Join-Path $Dir 'bin') -Filter '*.dll')
if ($bins.Count -eq 0) { throw "No DLL in $Dir\bin" }
foreach ($dll in $bins) {
    # Latin-1 maps every byte to one char, so byte strings are found as they are.
    $text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($dll.FullName))
    $found = @($markers | Where-Object { $text.Contains($_) })
    if ($text -cmatch '(?<!L)GPL version') { $found += 'GPL version (a GPL FFmpeg build)' }
    if ($found) { throw "$($dll.Name) contains code the closure table does not cover: $($found -join ', ')" }
}

Write-Host "FFmpeg closure OK: $($lines.Count) linked inputs; components: $(($used | ForEach-Object { if ($count[$_]) { "$_ ($($count[$_]))" } else { "$_ (headers)" } }) -join ', ')."
$used
