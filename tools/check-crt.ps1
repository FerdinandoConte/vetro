<#
.SYNOPSIS
  Fails if a shipped executable imports a DLL that the per-user installer does not provide: the dynamic Visual C++ runtime, or any
  non-Windows DLL that is not in the bundle (for example WebView2Loader.dll in a GNU-toolchain build of the tray).

.DESCRIPTION
  Reads the PE import tables (normal and delay-load) of each file. An imported DLL is accepted when it is
    - listed in -Bundled (the DLLs the installer puts next to the exe), or
    - an API set (api-ms-win-*, ext-ms-win-*), or
    - present in %WINDIR%\System32 (part of Windows), unless it is the VC++ runtime (VCRUNTIME*, MSVCP*, MSVCR*, CONCRT*, VCOMP*, VCCORLIB*, MFC*, UCRTBASED), which
      Windows may have for other programs but the installer does not install; the universal CRT (ucrtbase.dll) is part of Windows 10+.
  Anything else fails the check. Reads files only.

.PARAMETER Bundled
  Comma-separated names of the DLLs shipped next to the executables (tools/build-installer.ps1 takes them from installer/tauri.conf.json).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\check-crt.ps1 -Bundled avcodec-62.dll,avutil-60.dll target\release\Vetro.exe target\release\vetro-engine.exe
#>
[CmdletBinding(PositionalBinding = $false)]
param(
    [string]$Bundled = '',
    [Parameter(Mandatory, ValueFromRemainingArguments)][string[]]$Path
)

$ErrorActionPreference = 'Stop'
$bundledNames = @($Bundled -split ',' | Where-Object { $_ } | ForEach-Object { $_.Trim().ToLowerInvariant() })
$system32 = Join-Path $env:WINDIR 'System32'
$vcRuntime = '^(vcruntime|msvcp|msvcr|concrt|vcomp|vccorlib|mfc)\d+.*\.dll$|^ucrtbased\.dll$'

function Get-PeImports([string]$File) {
    $b = [IO.File]::ReadAllBytes($File)
    if ($b.Length -lt 0x40 -or $b[0] -ne 0x4D -or $b[1] -ne 0x5A) { throw "$File is not a PE file" }
    $pe = [BitConverter]::ToInt32($b, 0x3C)
    if ([BitConverter]::ToUInt32($b, $pe) -ne 0x4550) { throw "$File has no PE header" }
    $nsec = [int][BitConverter]::ToUInt16($b, $pe + 6)
    $optSize = [int][BitConverter]::ToUInt16($b, $pe + 20)
    $opt = $pe + 24
    $dirs = if ([BitConverter]::ToUInt16($b, $opt) -eq 0x20B) { $opt + 112 } else { $opt + 96 }   # PE32+ / PE32
    $secs = $opt + $optSize
    $toOff = {
        param([long]$rva)
        for ($i = 0; $i -lt $nsec; $i++) {
            $s = $secs + 40 * $i
            $va = [long][BitConverter]::ToUInt32($b, $s + 12)
            $span = [Math]::Max([long][BitConverter]::ToUInt32($b, $s + 8), [long][BitConverter]::ToUInt32($b, $s + 16))
            if ($rva -ge $va -and $rva -lt $va + $span) { return [int]([long][BitConverter]::ToUInt32($b, $s + 20) + $rva - $va) }
        }
        throw "${File}: RVA $rva is in no section"
    }
    $readName = {
        param([long]$rva)
        $o = & $toOff $rva
        $e = $o
        while ($e -lt $b.Length -and $b[$e] -ne 0) { $e++ }
        if ($e -ge $b.Length) { throw "${File}: unterminated DLL name" }
        [Text.Encoding]::ASCII.GetString($b, $o, $e - $o)
    }
    $names = New-Object 'System.Collections.Generic.List[string]'
    $imp = [long][BitConverter]::ToUInt32($b, $dirs + 8)     # directory 1: imports, 20-byte descriptors
    if ($imp -ne 0) {
        $d = & $toOff $imp
        while ([BitConverter]::ToUInt32($b, $d + 12) -ne 0) { $names.Add((& $readName ([long][BitConverter]::ToUInt32($b, $d + 12)))); $d += 20 }
    }
    $del = [long][BitConverter]::ToUInt32($b, $dirs + 13 * 8)  # directory 13: delay-load imports, 32-byte descriptors (RVA form)
    if ($del -ne 0) {
        $d = & $toOff $del
        while ([BitConverter]::ToUInt32($b, $d + 4) -ne 0) { $names.Add((& $readName ([long][BitConverter]::ToUInt32($b, $d + 4)))); $d += 32 }
    }
    $names | ForEach-Object { $_.ToLowerInvariant() } | Sort-Object -Unique
}

$bad = $false
foreach ($p in $Path) {
    $file = (Resolve-Path $p).Path
    $problems = @()
    foreach ($dll in (Get-PeImports $file)) {
        if ($dll -match $vcRuntime) { $problems += "$dll (dynamic VC++ runtime, not installed by the installer)" }
        elseif ($bundledNames -contains $dll) { }
        elseif ($dll -match '^(api|ext)-ms-win-') { }
        elseif (Test-Path (Join-Path $system32 $dll)) { }
        else { $problems += "$dll (not a Windows DLL and not in the bundle)" }
    }
    if ($problems) {
        Write-Host "FAIL $p imports: $($problems -join '; ')"
        $bad = $true
    } else {
        Write-Host "ok   $p imports only Windows DLLs and bundled ones"
    }
}
if ($bad) { exit 1 }
