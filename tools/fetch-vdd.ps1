<#
.SYNOPSIS
  Downloads the pinned Virtual Display Driver (x64, driver files only), checks its SHA-256 and unpacks it to third_party/vdd/.

.DESCRIPTION
  - The release is pinned (tag and exact file name); "latest" is never used.
  - The archive must match the hardcoded SHA-256, otherwise the script deletes it and fails (fail closed).
  - Nothing from the archive is executed, and the driver is NOT installed: installing it needs administrator rights
    and is a separate owner step (ADR-0017). The installer only copies these files into its "vdd" folder.
  - Per-file hashes: after unpacking, the SHA-256 of every file is listed and compared with tools/vdd-files.sha256 (pinned in
    the repository; fail closed on any difference). While that file does not exist the list is only printed, with the
    instruction to commit it. The list is also written to vdd\SHA256SUMS.txt in the bundle. That copy lives in a folder the
    user can write, so it is not a trust anchor: the administrator install step (ADR-0017) must check against the list
    pinned in the repository (or in the signed installer), not against this copy.
  - No administrator rights needed. third_party/vdd.pin holds the installed asset name: if it matches the pin, nothing
    is downloaded; if it differs, the build is downloaded again and replaces the old folder. A folder without a
    .pin file is never touched: the script stops and asks you to delete it.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-vdd.ps1
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

# Pinned release: VirtualDrivers/Virtual-Display-Driver 26.12.3 (IddCx 1.11), MIT, driver files for x64.
# To bump: pick a release, copy the asset name and its SHA-256 (`gh api repos/VirtualDrivers/Virtual-Display-Driver/releases/tags/<tag>`,
# field `digest`), confirm the SHA-256 of the file after downloading, and update this block in the same PR
# (together with the VDD sections of installer/notices-header.md and ARCHITECTURE section 5.1).
$Tag    = '26.12.3'
$Asset  = 'VirtualDisplayDriver-x64.Driver.Only.zip'
$Sha256 = '9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066'
$Url    = "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/$Tag/$Asset"

$RepoRoot   = Split-Path -Parent $PSScriptRoot
$ThirdParty = Join-Path $RepoRoot 'third_party'
$Dest       = Join-Path $ThirdParty 'vdd'
$Pin        = Join-Path $ThirdParty 'vdd.pin'
$Manifest   = Join-Path $PSScriptRoot 'vdd-files.sha256'

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$ProgressPreference = 'SilentlyContinue'

# One line per file, "<sha256>  <relative path with />", sorted by path, LF endings. SHA256SUMS.txt (written below) is not listed.
function Get-FileList([string]$Dir) {
    $root = (Resolve-Path $Dir).Path.TrimEnd('\')
    $rels = [string[]]@(Get-ChildItem -Path $Dir -Recurse -File | ForEach-Object { $_.FullName.Substring($root.Length + 1).Replace('\', '/') } | Where-Object { $_ -ne 'SHA256SUMS.txt' })
    [Array]::Sort($rels, [StringComparer]::Ordinal)   # same order on every PC and culture
    $lines = @($rels | ForEach-Object { '{0}  {1}' -f (Get-FileHash -Algorithm SHA256 -Path (Join-Path $Dir $_)).Hash.ToLowerInvariant(), $_ })
    ($lines -join "`n") + "`n"
}
function Test-Pinned([string]$List, [string]$What) {
    if (-not (Test-Path $Manifest)) {
        Write-Warning 'tools/vdd-files.sha256 does not exist yet: commit the list below as that file (it pins every file for the admin install step).'
        Write-Host $List
        return
    }
    $pinned = ([IO.File]::ReadAllText($Manifest) -replace "`r`n", "`n")
    if ($pinned -ne $List) { throw "File list of $What differs from tools/vdd-files.sha256. Nothing installed; delete third_party\vdd and third_party\vdd.pin to download it again. Got:`n$List" }
    Write-Host "Per-file SHA-256 OK ($What, tools/vdd-files.sha256)."
}

$installed = if (Test-Path $Pin) { (Get-Content -Path $Pin -Raw).Trim() } else { '' }
$wanted = "$Tag/$Asset"

if ((Test-Path $Dest) -and ($installed -eq $wanted)) {
    Write-Host "Already installed: $Dest (pin matches $wanted; not downloaded again)."
    # The folder is user-writable and the pin file only says what was once downloaded: check every file again.
    Test-Pinned (Get-FileList $Dest) "installed $wanted"
} else {
    # Checked before the download: an unknown folder is never deleted.
    if ((Test-Path $Dest) -and -not $installed) {
        throw "$Dest exists without $Pin. Delete that folder and run again."
    }
    New-Item -ItemType Directory -Path $ThirdParty -Force | Out-Null
    $Work = Join-Path $ThirdParty ('download-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $Work | Out-Null
    try {
        $Zip = Join-Path $Work $Asset
        Write-Host "Downloading $Asset ..."
        Invoke-WebRequest -Uri $Url -OutFile $Zip -UseBasicParsing

        $Actual = (Get-FileHash -Algorithm SHA256 -Path $Zip).Hash.ToLowerInvariant()
        if ($Actual -ne $Sha256) {
            Remove-Item -Force $Zip
            throw "SHA-256 mismatch for $Asset. Expected $Sha256, got $Actual. Archive deleted, nothing installed."
        }
        Write-Host 'SHA-256 OK.'

        $Unpacked = Join-Path $Work 'unpacked'
        Expand-Archive -Path $Zip -DestinationPath $Unpacked
        if (@(Get-ChildItem -Path $Unpacked -Recurse -File).Count -eq 0) { throw 'The archive is empty.' }

        $list = Get-FileList $Unpacked
        Test-Pinned $list $Asset
        [IO.File]::WriteAllText((Join-Path $Unpacked 'SHA256SUMS.txt'), $list, (New-Object System.Text.UTF8Encoding($false)))

        if (Test-Path $Dest) {
            Write-Host "Replacing $Dest (installed: '$installed', pinned: '$wanted')."
            Remove-Item -Recurse -Force -Path $Dest
        }
        Move-Item -Path $Unpacked -Destination $Dest
        Set-Content -Path $Pin -Value $wanted -Encoding ascii
    }
    finally {
        Remove-Item -Recurse -Force -Path $Work -ErrorAction SilentlyContinue
    }
}

Write-Host ''
Write-Host "VDD files in: $Dest (not installed: the driver needs a separate administrator step)."
