<#
.SYNOPSIS
  Installs Vetro's own minimal LGPL FFmpeg build (tools/ffmpeg/build.sh, ADR-0020) into third_party/ffmpeg/, after checking its SHA-256.

.DESCRIPTION
  - The build is pinned: exact file name and SHA-256 below. It is the zip tools/ffmpeg/build.sh writes; the build is reproducible,
    so CI rebuilding the recipe must give these exact bytes (CI installs its own build through -From and fails on any difference).
  - Where the zip comes from:
      -From <folder>  a folder with the published files, e.g. the "vetro-ffmpeg" artifact of a CI run
                      (gh run download <run-id> --repo FerdinandoConte/vetro --name vetro-ffmpeg --dir <folder>). The whole
                      folder is checked first, every time (tools/ffmpeg/verify-published.ps1): the zip and the source
                      archives against their pins, every file against SHA256SUMS;
      otherwise       the asset of the GitHub release $Release of this repository (published by the owner, see docs/adr/0020).
    Either way the SHA-256 must match, otherwise the file is deleted and nothing is installed (fail closed).
  - Nothing from the archive is executed. No administrator rights needed. It does not change environment variables: it prints the command to run.
  - third_party/ffmpeg/.pin holds the SHA-256 of the installed zip. If it matches the pin, nothing is installed again; if it differs
    (another build, or the earlier BtbN one), the folder is replaced. A folder without .pin is never touched: the script stops and asks you to delete it.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-ffmpeg.ps1
.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-ffmpeg.ps1 -From C:\temp\vetro-ffmpeg
#>
[CmdletBinding()]
param([string]$From = '')

$ErrorActionPreference = 'Stop'

# Pinned build: FFmpeg 8.1.4, recipe revision 1 (tools/ffmpeg/build.sh). To bump: change the recipe, let CI build it, copy the
# zip's SHA-256 from the "ffmpeg (build)" log (SHA256SUMS) into this block in the same PR; after merge the owner publishes the release.
$Release  = 'ffmpeg-8.1.4-1'
$Asset    = 'vetro-ffmpeg-8.1.4-1-win64.zip'
$Sha256   = '784a4c186f7cdfadbc010adb15175eb78bcfd4357aefa1f97879d082d9db21f7'
$Url      = "https://github.com/FerdinandoConte/vetro/releases/download/$Release/$Asset"

$RepoRoot   = Split-Path -Parent $PSScriptRoot
$ThirdParty = Join-Path $RepoRoot 'third_party'
$Dest       = Join-Path $ThirdParty 'ffmpeg'
$Pin        = Join-Path $Dest '.pin'
$Dlls       = 'avutil-60.dll', 'avcodec-62.dll'

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$ProgressPreference = 'SilentlyContinue'

# A folder is checked in full before anything else, also when the pinned build is already installed: this is how the owner
# checks the files before publishing them as the release (docs/it/GUIDA.md, section 13).
if ($From) { & (Join-Path $PSScriptRoot 'ffmpeg\verify-published.ps1') -Dir $From }

$installed = if (Test-Path $Pin) { (Get-Content -Path $Pin -Raw).Trim() } else { '' }

if ($installed -eq $Sha256 -and -not @($Dlls | Where-Object { -not (Test-Path (Join-Path $Dest "bin\$_")) })) {
    Write-Host "Already installed: $Dest ($Asset, SHA-256 matches the pin; not installed again)."
} else {
    # Checked first: a folder we did not install is never deleted.
    if ((Test-Path $Dest) -and -not (Test-Path $Pin)) {
        throw "$Dest exists without .pin. Delete that folder and run again."
    }
    New-Item -ItemType Directory -Path $ThirdParty -Force | Out-Null
    # Empty working folder inside third_party (same drive as the destination, so Move-Item works).
    $Work = Join-Path $ThirdParty ('download-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $Work | Out-Null
    try {
        $Zip = Join-Path $Work $Asset
        if ($From) {
            Copy-Item -LiteralPath (Join-Path $From $Asset) -Destination $Zip
        } else {
            Write-Host "Downloading $Asset (about 15 MB) ..."
            try { Invoke-WebRequest -Uri $Url -OutFile $Zip -UseBasicParsing }
            catch {
                throw ("Could not download $Url ($($_.Exception.Message)). If the release $Release is not published yet, take the " +
                    "'vetro-ffmpeg' artifact of a green CI run: gh run download <run-id> --repo FerdinandoConte/vetro --name vetro-ffmpeg " +
                    "--dir <folder>, then run this script with -From <folder>.")
            }
        }

        $Actual = (Get-FileHash -Algorithm SHA256 -Path $Zip).Hash.ToLowerInvariant()
        if ($Actual -ne $Sha256) {
            Remove-Item -Force $Zip
            throw "SHA-256 mismatch for $Asset. Expected $Sha256, got $Actual. File deleted, nothing installed."
        }
        Write-Host 'SHA-256 OK.'

        $Unpacked = Join-Path $Work 'unpacked'
        Expand-Archive -Path $Zip -DestinationPath $Unpacked
        # The archive has one top-level folder; its contents (bin, licenses, BUILDINFO.txt, closure.txt) become third_party/ffmpeg.
        $Inner = @(Get-ChildItem -Path $Unpacked -Directory)
        if ($Inner.Count -ne 1) { throw "Unexpected archive layout: $($Inner.Count) top-level folders." }

        if (Test-Path $Dest) {
            Write-Host "Replacing $Dest (installed: '$installed', pinned: $Asset $Sha256)."
            Remove-Item -Recurse -Force -Path $Dest
        }
        Move-Item -Path $Inner[0].FullName -Destination $Dest
        Set-Content -Path $Pin -Value $Sha256 -Encoding ascii
    }
    finally {
        Remove-Item -Recurse -Force -Path $Work -ErrorAction SilentlyContinue
    }
}

foreach ($d in $Dlls) { if (-not (Test-Path (Join-Path $Dest "bin\$d"))) { throw "$d not found in $Dest\bin" } }

Write-Host ''
Write-Host "FFmpeg installed in: $Dest"
Write-Host 'To let the build find it, run once in PowerShell (no admin needed):'
Write-Host "  [Environment]::SetEnvironmentVariable('FFMPEG_DIR', '$Dest', 'User')"
Write-Host 'Open a new terminal afterwards so the variable is visible.'
