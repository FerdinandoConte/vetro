<#
.SYNOPSIS
  One HIL run (ARCHITECTURE section 11, ADR-0012): build, install, measure with the real tablet,
  compare with bench/baseline.json, post the Markdown summary to the milestone's tracking issue.

.DESCRIPTION
  Steps: check the tablet, adb, gh and FFmpeg; build the engine, the analyser, the loopback bench
  (PC and tablet) and the APK, each only when tools/idle-guard.ps1 says no pause; install the APK
  and push the bench; wait until the PC is idle (bench_ok); run the ADR-0006 loopback bench on the
  PC and on the tablet; start the engine with the GPU test pattern (-Pattern) and a pairing code, open the
  code on the tablet (the owner taps Pair); measure for -Seconds; stop the engine; check the
  machine again; analyse; post.

  A run that is not bench_ok at both checks is NOISY: the summary says so and nothing is gated.
  Messages are in Italian for the owner. Files go to bench/hil/raw/<time>/ (git-ignored). The
  pairing code is passed to adb in memory and never written to a file or a log.

  Builds use the MSVC toolchain of rust-toolchain.toml's channel unless RUSTUP_TOOLCHAIN is set
  (rustup has no host field, so a gnu default host would otherwise build for gnu, #108); a
  missing toolchain or target stops the run with the owner's one-time command. -Transport usb binds
  the engine to the USB tethering adapter (found, or checked when -Bind names it) and stops when
  there is none, so a USB run never goes over Wi-Fi.

  Exit code: 0 done (gate passed, noisy, or no baseline yet); 10 performance gate failed;
  2 wrong parameters (1 when PowerShell itself rejects one); 3 setup, device or run problem (the
  message says what to do).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -NoPost -SkipBuild

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14 -Pattern scripted -Seconds 120

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -SelfTest
#>
[CmdletBinding(DefaultParameterSetName = 'Run')]
param(
    [Parameter(ParameterSetName = 'Run', Mandatory)][ValidateSet('usb', 'wifi')][string]$Transport,
    # The milestone's tracking issue (M1: 14). Required unless -NoPost.
    [int]$Issue = 0,
    [switch]$NoPost,
    [ValidateRange(10, 3600)][int]$Seconds = 60,
    # Engine test pattern: gpu-bars (always moving) or scripted (moving 10 s / still 10 s, per-phase summary);
    # desktop: no pattern, the virtual monitor's real desktop (M1-9; frames only while something on it moves; not gated).
    [ValidateSet('gpu-bars', 'scripted', 'desktop', IgnoreCase = $false)][string]$Pattern = 'gpu-bars',
    # How long to wait for the PC to become idle (bench_ok) before measuring anyway as NOISY.
    [ValidateRange(0, 240)][int]$WaitIdleMinutes = 30,
    # Engine listening address ip:port. Wi-Fi default: the engine's own choice. USB: must be the
    # tethering adapter's IPv4; left out, the script finds it and uses port 47800.
    [string]$Bind,
    [switch]$SkipBuild,
    # Store this run's percentiles in bench/baseline.json (valid runs only); merge it by PR.
    [switch]$UpdateBaseline,
    # Checks the toolchain and USB tethering logic, then prints what a run would pick on this PC; no tablet, no build.
    [Parameter(ParameterSetName = 'SelfTest', Mandatory)][switch]$SelfTest
)

$ErrorActionPreference = 'Stop'
# Installs are the owner's step (CLAUDE.md). Without this rustup downloads a missing toolchain named by
# RUSTUP_TOOLCHAIN on its first call, even "rustup toolchain list" (seen with rustup 1.29.3).
$env:RUSTUP_AUTO_INSTALL = '0'
$Repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Set-Location $Repo

$BenchFrames = 2400   # 20 s at 120 fps per mode
$BenchBytes = 52000   # about 50 Mbit/s at 120 fps
$PairTimeoutSec = 300 # the pairing code is valid 5 minutes
$WarmupSec = 2        # vetro-hil leaves the first 2 s of a session out of the stages
$GuardCpuSec = 5      # both validity checks average CPU over 5 s, so they mean the same thing (#115)
$DeviceBench = '/data/local/tmp/vetro-loopback-bench'
$EngineExe = Join-Path $Repo 'target\release\vetro-engine.exe'
$HilExe = Join-Path $Repo 'target\release\vetro-hil.exe'
$HostBench = Join-Path $Repo 'target\release\examples\loopback_bench.exe'
$TabletBench = Join-Path $Repo 'target\aarch64-linux-android\release\examples\loopback_bench'
$BuiltApk = Join-Path $Repo 'android\app\build\outputs\apk\debug\app-debug.apk'

function Say([string]$Text) { Write-Host "[hil] $Text" }
function Stop-Run([int]$Code, [string]$Text) {
    Write-Host "[hil] PROBLEMA: $Text" -ForegroundColor Red
    exit $Code
}
function Assert-Native([string]$What) {
    if ($LASTEXITCODE -ne 0) { Stop-Run 3 "$What non riuscito (codice $LASTEXITCODE). Scrivi a Claude cosa vedi qui sopra." }
}

# Runs a native tool and returns its stdout and stderr as text lines. Windows PowerShell 5.1 turns
# a redirected stderr line into an error record, which 'Stop' would make fatal; adb and gh write
# progress there. Check $LASTEXITCODE afterwards.
function Invoke-Quiet([scriptblock]$Command) {
    $ErrorActionPreference = 'Continue'
    & $Command 2>&1 | ForEach-Object { "$_" }
}

# -CpuSeconds: mean CPU load over that many seconds (idle-guard.ps1, #115); builds need only the RAM pause.
function Get-Guard([int]$CpuSeconds = 1) {
    $text = & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $Repo 'tools\idle-guard.ps1') -CpuSeconds $CpuSeconds | Out-String
    [pscustomobject]@{ Text = $text; Value = ($text | ConvertFrom-Json) }
}

# CLAUDE.md machine etiquette: no build while the guard says pause; below-normal priority while the owner is active.
function Wait-BuildSlot {
    for ($i = 0; $i -lt 30; $i++) {
        $g = (Get-Guard).Value
        if (-not $g.policy.pause) {
            $prio = if ($g.policy.mode -eq 'idle') { 'Normal' } else { 'BelowNormal' }
            [System.Diagnostics.Process]::GetCurrentProcess().PriorityClass = $prio
            return [int]$g.policy.max_jobs
        }
        Say "Poca memoria libera ($($g.free_ram_gb) GB): aspetto un minuto prima di compilare."
        Start-Sleep -Seconds 60
    }
    Stop-Run 3 'Memoria ancora bassa dopo 30 minuti: chiudi qualche programma e rilancia.'
}

# ---- Toolchain and USB tethering (pure functions; -SelfTest checks them) -------------------
# rust-toolchain.toml cannot name the host (rustup has no field for it): on a PC whose rustup
# default host is gnu, "stable" is the gnu toolchain, which has no android target (#108).
function Get-MsvcToolchain([string]$Toml) {
    if ($Toml -notmatch '(?m)^\s*channel\s*=\s*"([^"]+)"') { throw 'rust-toolchain.toml has no channel' }
    "$($Matches[1])-x86_64-pc-windows-msvc"
}

# $List: the lines of "rustup toolchain list", e.g. "stable-x86_64-pc-windows-msvc (default)".
function Test-ToolchainInstalled([string]$Tc, [string[]]$List) {
    @($List | Where-Object { $_ } | ForEach-Object { ($_ -split ' ')[0] } | Where-Object { $_ -eq $Tc -or $_ -like "$Tc-*" }).Count -gt 0
}

function Get-RustHost([string[]]$RustcVv) {
    foreach ($l in @($RustcVv)) { if ($l -match '^host: (\S+)') { return $Matches[1] } }
}

# shortcut: the tethering adapter is recognised by its driver's name (Android RNDIS, Windows 11's
# UsbNcm), the same rule as the engine's discovery::is_tether (TETHER_DRIVERS); a tablet whose
# driver is named otherwise needs adding in both places.
$TetherDriver = 'Remote NDIS|RNDIS|UsbNcm'

# The USB tethering adapters among $Nics (Description, Up, Index, Profile, IPv4) that have a
# usable address; link-local 169.254/16 means tethering is on but DHCP has not answered yet.
function Select-Tether($Nics) {
    foreach ($n in @($Nics)) {
        $ips = @($n.IPv4 | Where-Object { $_ -and $_ -notlike '169.254.*' })
        if ($n.Up -and $n.Description -match $TetherDriver -and $ips.Count) {
            [pscustomobject]@{ Index = $n.Index; Profile = $n.Profile; IPv4 = $ips }
        }
    }
}

# The engine's address for a USB run: -Bind if it is a tethering adapter's IPv4, else the only
# tethering address with port 47800. Throws the owner's Italian message otherwise.
function Resolve-UsbBind([string]$Bind, $Tethers) {
    $Tethers = @($Tethers | Where-Object { $_ })
    $all = @($Tethers | ForEach-Object { $_.IPv4 })
    if (-not $all) {
        throw "Con -Transport usb serve il Tethering USB, che ora non e' attivo: collega il tablet con il cavo, poi sul tablet apri Impostazioni, cerca `"Tethering USB`" e attivalo. Aspetta qualche secondo e rilancia."
    }
    $shown = $all -join ', '
    if ($Bind) {
        if ($Bind -notmatch '^(\d{1,3}(?:\.\d{1,3}){3}):\d{1,5}$') { throw "-Bind deve essere indirizzo:porta, per esempio 192.168.42.129:47800 (ora e' `"$Bind`")." }
        $ip = $Matches[1]
        $t = @($Tethers | Where-Object { $_.IPv4 -contains $ip })
        if (-not $t) { throw "$ip non e' l'indirizzo del Tethering USB (che ora e' $shown). Togli -Bind: con -Transport usb lo trovo da solo." }
    } else {
        if ($all.Count -gt 1) { throw "Ci sono piu' indirizzi di Tethering USB ($shown): scegline uno con -Bind, per esempio -Bind $($all[0]):47800, e rilancia." }
        $t = $Tethers
        $Bind = "$($all[0]):47800"
    }
    # The firewall rule is for Private networks only (ARCHITECTURE section 8); Windows marks the tethering network Public.
    # No profile yet: Windows is still identifying the network, and Set-NetConnectionProfile would fail.
    if (-not $t[0].Profile) {
        throw "Windows sta ancora riconoscendo la rete del Tethering USB. Aspetta qualche secondo e rilancia."
    }
    if ($t[0].Profile -ne 'Private') {
        throw "Windows tratta la rete del Tethering USB come Pubblica e blocca il tablet. Apri PowerShell come amministratore, esegui: Set-NetConnectionProfile -InterfaceIndex $($t[0].Index) -NetworkCategory Private  e rilancia."
    }
    $Bind
}

# A Wi-Fi run must not go over the cable: since M1-14 the engine lists the tethering address
# first and the app dials it. Throws the owner's Italian message when tethering is on.
function Assert-NoTether($Tethers) {
    $all = @(@($Tethers | Where-Object { $_ }) | ForEach-Object { $_.IPv4 })
    if ($all) { throw "Con -Transport wifi il Tethering USB deve essere spento (ora e' acceso: $($all -join ', ')), se no il tablet usa il cavo. Sul tablet apri Impostazioni, cerca `"Tethering USB`", spegnilo e rilancia." }
}

function Get-Nics {
    foreach ($a in @(Get-NetAdapter)) {
        $p = Get-NetConnectionProfile -InterfaceIndex $a.ifIndex -ErrorAction SilentlyContinue
        [pscustomobject]@{
            Description = $a.InterfaceDescription; Up = ($a.Status -eq 'Up'); Index = $a.ifIndex
            Profile = $(if ($p) { "$($p.NetworkCategory)" } else { '' })
            IPv4 = @(Get-NetIPAddress -InterfaceIndex $a.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue | ForEach-Object { $_.IPAddress })
        }
    }
}

function Invoke-SelfTest {
    $script:n = 0
    function Ok($What, $Cond) { if (-not $Cond) { throw "SelfTest FAILED: $What" }; Write-Host "ok   $What"; $script:n++ }
    function Throws($What, [scriptblock]$Do, $Like) {
        $msg = ''
        try { & $Do | Out-Null } catch { $msg = "$_" }
        Ok "$What ($msg)" ($msg -and $msg -like $Like)
    }
    $toml = [IO.File]::ReadAllText((Join-Path $Repo 'rust-toolchain.toml'))

    Ok 'stable channel gives stable msvc' ((Get-MsvcToolchain "[toolchain]`nchannel = `"stable`"`ncomponents = [`"rustfmt`"]") -eq 'stable-x86_64-pc-windows-msvc')
    Ok 'a pinned version keeps its number' ((Get-MsvcToolchain 'channel = "1.85.0"') -eq '1.85.0-x86_64-pc-windows-msvc')
    Ok "the repository's rust-toolchain.toml gives an msvc toolchain" ((Get-MsvcToolchain $toml) -like '*-x86_64-pc-windows-msvc')
    Throws 'a file with no channel is refused' { Get-MsvcToolchain '[toolchain]' } '*no channel*'

    $list = @('stable-x86_64-pc-windows-gnu (active)', 'stable-x86_64-pc-windows-msvc (default)')
    Ok 'an installed msvc toolchain is found' (Test-ToolchainInstalled 'stable-x86_64-pc-windows-msvc' $list)
    Ok 'gnu only: msvc is missing' (-not (Test-ToolchainInstalled 'stable-x86_64-pc-windows-msvc' @('stable-x86_64-pc-windows-gnu (default)')))
    Ok 'a short name matches its full name' (Test-ToolchainInstalled 'stable' $list)
    Ok 'a prefix that is no name is missing' (-not (Test-ToolchainInstalled 'stable-x86_64-pc-windows-msv' $list))
    Ok 'no toolchains: missing' (-not (Test-ToolchainInstalled 'stable-x86_64-pc-windows-msvc' @()))

    $vv = @('rustc 1.92.0 (ded5c06cf 2026-12-08)', 'binary: rustc', 'host: x86_64-pc-windows-gnu', 'release: 1.92.0')
    Ok 'host read from rustc -vV' ((Get-RustHost $vv) -eq 'x86_64-pc-windows-gnu')
    Ok 'no host line: empty' (-not (Get-RustHost @('error: something')))

    function Nic($Desc, $Up, $Index, $Category, $Ip) { [pscustomobject]@{ Description = $Desc; Up = $Up; Index = $Index; Profile = $Category; IPv4 = @($Ip) } }
    $rndis = Nic 'Remote NDIS based Internet Sharing Device' $true 21 'Private' '192.168.42.10'
    $samsung = Nic 'SAMSUNG Mobile USB Remote NDIS Network Device' $true 25 'Private' '192.168.42.20'
    $ncmPublic = Nic 'UsbNcm Host Device' $true 22 'Public' '10.0.0.5'
    $wifi = Nic 'Intel(R) Wi-Fi 6E AX211 160MHz' $true 9 'Private' '192.168.1.20'
    $apipa = Nic 'Remote NDIS based Internet Sharing Device' $true 23 'Private' '169.254.3.4'
    $down = Nic 'Remote NDIS based Internet Sharing Device' $false 24 'Private' '192.168.42.11'
    $noIp = [pscustomobject]@{ Description = 'UsbNcm Host Device'; Up = $true; Index = 26; Profile = ''; IPv4 = @() }

    $found = @(Select-Tether @($rndis, $ncmPublic, $wifi, $apipa, $down, $noIp, $samsung))
    Ok 'only tethering adapters that are up with a usable address' ((($found | ForEach-Object { $_.Index }) -join ',') -eq '21,22,25')
    Ok 'Wi-Fi, a link-local and a down adapter are no tethering' (@(Select-Tether @($wifi, $apipa, $down, $noIp)).Count -eq 0)

    Ok 'one tethering adapter: its address with port 47800' ((Resolve-UsbBind '' (Select-Tether @($wifi, $rndis))) -eq '192.168.42.10:47800')
    Ok '-Bind on the tethering address is kept' ((Resolve-UsbBind '192.168.42.10:47801' (Select-Tether @($wifi, $rndis))) -eq '192.168.42.10:47801')
    Ok '-Bind picks one of two tethering adapters' ((Resolve-UsbBind '192.168.42.20:47800' (Select-Tether @($rndis, $samsung))) -eq '192.168.42.20:47800')
    Throws 'no tethering stops (the 2026-12-20 runs)' { Resolve-UsbBind '' (Select-Tether @($wifi)) } '*Tethering USB*'
    Throws 'tethering not ready yet stops' { Resolve-UsbBind '' (Select-Tether @($wifi, $apipa)) } '*Tethering USB*'
    Throws '-Bind with no tethering on stops with the tethering steps' { Resolve-UsbBind '192.168.1.20:47800' (Select-Tether @($wifi)) } '*Tethering USB, che ora non e''*'
    Throws '-Bind on the Wi-Fi address stops' { Resolve-UsbBind '192.168.1.20:47800' (Select-Tether @($wifi, $rndis)) } '*192.168.1.20 non e''*192.168.42.10*'
    Throws '-Bind on every interface stops' { Resolve-UsbBind '0.0.0.0:47800' (Select-Tether @($rndis)) } '*0.0.0.0 non e''*'
    Throws '-Bind on a near address stops' { Resolve-UsbBind '192.168.42.1:47800' (Select-Tether @($rndis)) } '*192.168.42.1 non e''*'
    Throws '-Bind without a port stops' { Resolve-UsbBind '192.168.42.10' (Select-Tether @($rndis)) } '*indirizzo:porta*'
    Throws '-Bind with a name stops' { Resolve-UsbBind 'tablet:47800' (Select-Tether @($rndis)) } '*indirizzo:porta*'
    Throws 'two tethering adapters ask for -Bind' { Resolve-UsbBind '' (Select-Tether @($rndis, $samsung)) } '*-Bind*192.168.42.10:47800*'
    Throws 'a Public tethering network stops with the admin command' { Resolve-UsbBind '' (Select-Tether @($ncmPublic)) } '*Set-NetConnectionProfile -InterfaceIndex 22 -NetworkCategory Private*'
    $identifying = Nic 'UsbNcm Host Device' $true 27 '' '192.168.42.30'
    Throws 'a tethering network still being identified asks to wait, not for the admin command' { Resolve-UsbBind '' (Select-Tether @($identifying)) } '*ancora riconoscendo*'
    Ok 'a Wi-Fi run goes on with tethering off' ($null -eq (Assert-NoTether (Select-Tether @($wifi, $apipa, $down))))
    Throws 'a Wi-Fi run stops with tethering on' { Assert-NoTether (Select-Tether @($wifi, $rndis)) } '*spento*192.168.42.10*'
    Throws 'a Public tethering network stops with -Bind too' { Resolve-UsbBind '10.0.0.5:47800' (Select-Tether @($ncmPublic)) } '*-InterfaceIndex 22 *'

    # The validity checks depend on idle-guard.ps1's policy and CPU averaging (#115).
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $Repo 'tools\idle-guard.ps1') -SelfTest | Out-Null
    Ok 'idle-guard.ps1 -SelfTest passes (policy and CPU averaging)' ($LASTEXITCODE -eq 0)

    # This PC, read only: what a run would pick now. Informational, never fails.
    try {
        $tc = if ($env:RUSTUP_TOOLCHAIN) { $env:RUSTUP_TOOLCHAIN } else { Get-MsvcToolchain $toml }
        Write-Host "this PC: builds would use $tc (installed: $(Test-ToolchainInstalled $tc @(Invoke-Quiet { & rustup toolchain list })))"
    } catch { Write-Host "this PC: toolchain not checked: $_" }
    try { Write-Host "this PC: -Transport usb would bind $(Resolve-UsbBind '' (Select-Tether (Get-Nics)))" }
    catch { Write-Host "this PC: -Transport usb would stop: $_" }
    Write-Host "SelfTest passed ($script:n cases)."
}
if ($SelfTest) { Invoke-SelfTest; exit 0 }

# ---- 1. Checks that need no build ---------------------------------------------------------
if ($UpdateBaseline -and $Pattern -cne 'gpu-bars') { Stop-Run 2 'La base di confronto (-UpdateBaseline) si misura solo con -Pattern gpu-bars: togli uno dei due.' }
if (-not $NoPost -and $Issue -le 0) { Stop-Run 2 'Manca -Issue (il numero della issue di tappa, per la M1 e'' 14), oppure usa -NoPost.' }
# Without this a "usb" run is only a label: the engine and the pairing URI would use the Wi-Fi address (#108).
if ($Transport -eq 'usb') {
    try { $Bind = Resolve-UsbBind $Bind (Select-Tether (Get-Nics)) } catch { Stop-Run 3 $_.Exception.Message }
    Say "Tethering USB trovato: il motore ascoltera' su $Bind."
} else {
    try { Assert-NoTether (Select-Tether (Get-Nics)) } catch { Stop-Run 3 $_.Exception.Message }
}

$adb = (Get-Command adb -ErrorAction SilentlyContinue).Source
if (-not $adb -and $env:ANDROID_HOME) { $adb = Join-Path $env:ANDROID_HOME 'platform-tools\adb.exe' }
if (-not $adb -or -not (Test-Path $adb)) { Stop-Run 3 'adb non trovato. Serve Android Studio (platform-tools): vedi GUIDA sezione 14.' }

# "<serial><TAB><state>" lines only; skips the header and "* daemon started" notes.
$devLines = @(Invoke-Quiet { & $adb devices } | Where-Object { $_ -match '^[^\s*]+\t\S+' })
$ready = @($devLines | Where-Object { $_ -match '\tdevice$' })
if ($devLines | Where-Object { $_ -match 'unauthorized' }) {
    Stop-Run 3 'Il tablet non ha ancora autorizzato questo PC: sbloccalo e premi Consenti sulla richiesta di debug USB, poi rilancia.'
}
if ($ready.Count -eq 0) { Stop-Run 3 'Nessun tablet collegato: collega il tablet con il cavo USB (debug USB attivo, GUIDA sezione 14) e rilancia.' }
if ($ready.Count -gt 1) { Stop-Run 3 'Ci sono piu'' dispositivi Android collegati: lascia collegato solo il tablet e rilancia.' }
$serial = ($ready[0] -split '\s+')[0]   # used for adb -s only; never printed or posted
function Invoke-Adb { & $adb -s $serial @args }

if (-not $NoPost) {
    Invoke-Quiet { & gh auth status } | Out-Null
    if ($LASTEXITCODE -ne 0) { Stop-Run 3 'gh non e'' collegato a GitHub: esegui "gh auth login" oppure usa -NoPost.' }
}

$ffmpeg = if ($env:FFMPEG_DIR) { $env:FFMPEG_DIR } else { Join-Path $Repo 'third_party\ffmpeg' }
if (-not (Test-Path (Join-Path $ffmpeg 'bin'))) {
    Stop-Run 3 'FFmpeg manca: esegui "powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-ffmpeg.ps1" e rilancia.'
}
$env:FFMPEG_DIR = $ffmpeg

if (-not $SkipBuild) {
    # Inherited by cargo, cargo ndk and their rustc; it overrides rust-toolchain.toml, whose channel it keeps.
    if (-not $env:RUSTUP_TOOLCHAIN) { $env:RUSTUP_TOOLCHAIN = Get-MsvcToolchain ([IO.File]::ReadAllText((Join-Path $Repo 'rust-toolchain.toml'))) }
    $tc = $env:RUSTUP_TOOLCHAIN
    # The owner's command instead of rustup's error (auto-install is off, above).
    if (-not (Test-ToolchainInstalled $tc @(Invoke-Quiet { & rustup toolchain list }))) {
        Stop-Run 3 "Manca Rust per Windows (MSVC). Una volta sola esegui: rustup toolchain install $tc --profile minimal --component rustfmt,clippy --target aarch64-linux-android  poi rilancia."
    }
    $rustc = @(Invoke-Quiet { & rustc -vV }); Assert-Native 'Il controllo di Rust (rustc -vV)'
    $rustHost = Get-RustHost $rustc
    if ($rustHost -notlike '*-pc-windows-msvc') {
        Stop-Run 3 "RUSTUP_TOOLCHAIN=$tc compila per $rustHost, ma il motore va compilato con MSVC: togli la variabile (in questa finestra: Remove-Item Env:RUSTUP_TOOLCHAIN) e rilancia."
    }
    if (-not (@(Invoke-Quiet { & rustup target list --installed --toolchain $tc }) -contains 'aarch64-linux-android')) {
        Stop-Run 3 "Manca il pezzo di Rust per compilare per il tablet. Una volta sola esegui: rustup target add aarch64-linux-android --toolchain $tc  poi rilancia."
    }
}

# ---- 2. Build -----------------------------------------------------------------------------
if (-not $SkipBuild) {
    Say "Compilo motore, analisi e banco di prova con Rust $tc ($rustHost); puo' volerci qualche minuto."
    $jobs = Wait-BuildSlot
    & cargo build --release -j $jobs -p vetro-engine -p vetro-hil; Assert-Native 'La compilazione del motore'
    $jobs = Wait-BuildSlot
    & cargo build --release -j $jobs -p vetro-transport --example loopback_bench; Assert-Native 'La compilazione del banco di prova'
    $jobs = Wait-BuildSlot
    & cargo ndk -t arm64-v8a build --release -j $jobs -p vetro-transport --example loopback_bench; Assert-Native 'La compilazione del banco di prova per il tablet'
    $jobs = Wait-BuildSlot
    & cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs build --release -j $jobs -p vetro-client; Assert-Native 'La compilazione della libreria del tablet'
    $jobs = Wait-BuildSlot
    & (Join-Path $Repo 'android\gradlew.bat') -p (Join-Path $Repo 'android') assembleDebug --no-daemon "--max-workers=$jobs"; Assert-Native "La compilazione dell'app"
}
# Builds may have run below normal (owner active); the benches and the engine inherit this
# process's class, so every run measures at the same, normal priority.
[System.Diagnostics.Process]::GetCurrentProcess().PriorityClass = 'Normal'
$Apk = $BuiltApk
foreach ($f in @($EngineExe, $HilExe, $HostBench, $TabletBench, $Apk)) {
    if (-not (Test-Path $f)) { Stop-Run 3 "Manca $(Split-Path -Leaf $f): rilancia senza -SkipBuild." }
}

# ---- 3. Install ---------------------------------------------------------------------------
Say "Installo l'app sul tablet."
$out = Invoke-Quiet { Invoke-Adb install -r $Apk } | Out-String
if ($out -match 'INSTALL_FAILED_UPDATE_INCOMPATIBLE') {
    Stop-Run 3 'Sul tablet c''e'' una Vetro firmata in un altro modo. Una volta sola: "adb uninstall dev.vetro.app" (cancella gli abbinamenti salvati nel tablet), poi rilancia.'
}
if ($out -notmatch 'Success') { Stop-Run 3 "Installazione dell'app non riuscita. Sblocca il tablet e accetta eventuali richieste, poi rilancia." }
Invoke-Quiet { Invoke-Adb push $TabletBench $DeviceBench } | Out-Null; Assert-Native 'La copia del banco di prova sul tablet'
Invoke-Adb shell chmod 755 $DeviceBench; Assert-Native 'Il permesso al banco di prova'
$model = (Invoke-Adb shell getprop ro.product.model | Out-String).Trim()

$runDir = Join-Path $Repo ("bench\hil\raw\" + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Force $runDir | Out-Null
# Which compiler built this run's binaries (#108); with -SkipBuild that is not known here.
if (-not $SkipBuild) { $rustc | Out-File -Encoding utf8 (Join-Path $runDir 'rustc.txt') }

# ---- 4. Wait until the PC is idle ---------------------------------------------------------
Say 'Da ora NON toccare il PC (mouse e tastiera): la misura vale solo se il PC e'' fermo da 10 minuti, in carica e con la CPU sotto il 20 %. Il tablet puoi toccarlo.'
$deadline = (Get-Date).AddMinutes($WaitIdleMinutes)
while ($true) {
    $g = Get-Guard $GuardCpuSec
    if ($g.Value.policy.bench_ok) { break }
    if ((Get-Date) -ge $deadline) {
        Say 'Il PC non e'' tornato a riposo in tempo: misuro lo stesso, ma il risultato sara'' NOISY (non conta per il controllo).'
        break
    }
    Start-Sleep -Seconds 60
}
$guardStart = Join-Path $runDir 'guard-start.json'
$g.Text | Out-File -Encoding utf8 $guardStart

# ---- 5. ADR-0006: QUIC vs raw UDP on each device ------------------------------------------
Say 'Banco QUIC contro UDP sul PC e sul tablet (circa un minuto e mezzo).'
$benchPc = Join-Path $runDir 'bench-pc.txt'
$benchTablet = Join-Path $runDir 'bench-tablet.txt'
Invoke-Quiet { & $HostBench $BenchFrames $BenchBytes 0 } | Out-File -Encoding utf8 $benchPc
Invoke-Quiet { Invoke-Adb shell $DeviceBench $BenchFrames $BenchBytes 0 } | Out-File -Encoding utf8 $benchTablet

# ---- 6. Engine session with the real encoder ----------------------------------------------
$tele = Join-Path $runDir 'telemetry.jsonl'
$engineArgs = "--pair --telemetry-out `"$tele`""
if ($Pattern -cne 'desktop') { $engineArgs = "--no-vdd --test-pattern $Pattern $engineArgs" }
if ($Bind) { $engineArgs += " --bind $Bind" }
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $EngineExe
$psi.Arguments = $engineArgs
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$psi.EnvironmentVariables['FFMPEG_DIR'] = $ffmpeg
$engineLog = [System.IO.StreamWriter]::new((Join-Path $runDir 'engine.log'))
$engine = [System.Diagnostics.Process]::Start($psi)
$script:errLine = $engine.StandardError.ReadLineAsync()

# Copies the engine's stderr to engine.log until $UntilSec passes or $Stop matches a line;
# returns the matching line (or $null). Draining also keeps the engine from blocking on a full pipe.
function Read-Engine([double]$UntilSec, [string]$Stop) {
    $end = (Get-Date).AddSeconds($UntilSec)
    while ((Get-Date) -lt $end) {
        if ($script:errLine.Wait(200)) {
            $line = $script:errLine.Result
            if ($null -eq $line) { return 'ENGINE EXITED' }
            $engineLog.WriteLine($line)
            $script:errLine = $engine.StandardError.ReadLineAsync()
            if ($Stop -and $line -match $Stop) { return $line }
        }
    }
    return $null
}
function Stop-Engine {
    if (-not $engine.HasExited) { $engine.Kill() }
    # shortcut: the engine has no stop command until the tray IPC (M1-12), so it is killed; its
    # telemetry writer flushes every 10 ms, and vetro-hil skips a cut last line.
    $engine.WaitForExit(5000) | Out-Null
    $engineLog.Close()
}

$uriTask = $engine.StandardOutput.ReadLineAsync()
if (-not $uriTask.Wait(15000) -or $null -eq $uriTask.Result) {
    Stop-Engine
    Stop-Run 3 'Il motore non e'' partito. Se Vetro e'' gia'' acceso, chiudilo e rilancia; altrimenti guarda engine.log nella cartella della prova e scrivi a Claude.'
}
$uri = $uriTask.Result.Trim()
# Trust boundary: only the engine's own pairing URI goes to the tablet's shell.
if ($uri -notmatch '^vetro://pair\?[A-Za-z0-9=&%._:,-]+$') { Stop-Engine; Stop-Run 3 'Il motore ha stampato un codice di abbinamento inatteso.' }
# The screen went off during the idle wait: wake it so the owner only has to unlock.
Invoke-Quiet { Invoke-Adb shell input keyevent KEYCODE_WAKEUP } | Out-Null
Invoke-Quiet { Invoke-Adb shell am start -a android.intent.action.VIEW -d "'$uri'" } | Out-Null
$uri = $null
Assert-Native "L'apertura di Vetro sul tablet"
1..3 | ForEach-Object { [console]::Beep(880, 250) }
Say 'Sblocca il TABLET e tocca "Pair" (hai 5 minuti). Poi lascialo acceso sullo stream.'

# "session with <peer>" or "... (newly paired)"; not "... refused: unpaired".
$hit = Read-Engine $PairTimeoutSec '^vetro-engine: session with (?!.*(refused|ended))'
if (-not $hit -or $hit -eq 'ENGINE EXITED') {
    Stop-Engine
    $link = if ($Transport -eq 'usb') { 'il cavo sia collegato e il Tethering USB acceso' } else { 'PC e tablet siano sulla stessa rete (Wi-Fi Privata)' }
    Stop-Run 3 "Il tablet non si e' collegato entro 5 minuti. Controlla che $link e rilancia."
}
Say "Collegato. Misuro per $Seconds secondi."
$ended = Read-Engine ($Seconds + $WarmupSec) '(ended|EXITED)'
Stop-Engine
if ($ended) { Stop-Run 3 'La sessione si e'' chiusa durante la misura: guarda engine.log e scrivi a Claude.' }

# Stop-Engine waited for the engine to exit; settle 5 s so its teardown (one reading of 57 % in
# run 31) falls outside the 5 s mean that follows (#115).
Start-Sleep -Seconds 5
$guardEnd = Join-Path $runDir 'guard-end.json'
(Get-Guard $GuardCpuSec).Text | Out-File -Encoding utf8 $guardEnd

# ---- 7. Analyse and post ------------------------------------------------------------------
$commit = (& git rev-parse --short HEAD | Out-String).Trim()
# Dirty means a changed tracked file; untracked files (notes, review checkouts) build nothing here.
if (& git status --porcelain --untracked-files=no) { $commit += '-dirty' }
$summary = Join-Path $runDir 'summary.md'
$hilArgs = @(
    '--telemetry', $tele, '--transport', $Transport, '--baseline', 'bench\baseline.json',
    '--guard', $guardStart, '--guard', $guardEnd, '--bench', $benchPc, '--bench', $benchTablet,
    '--date', (Get-Date -Format 'yyyy-MM-dd HH:mm'), '--commit', $commit, '--device', $model,
    '--pattern', $Pattern, '--warmup-ms', ($WarmupSec * 1000), '--out', $summary
)
if ($UpdateBaseline) { $hilArgs += @('--write-baseline', 'bench\baseline.json') }
& $HilExe @hilArgs
$gate = $LASTEXITCODE
if ($gate -ge 2) { Stop-Run 3 "L'analisi non e'' riuscita: scrivi a Claude il messaggio qui sopra." }
Get-Content $summary

if (-not $NoPost) {
    & gh issue comment $Issue --body-file $summary; Assert-Native 'La pubblicazione del riassunto'
    Say "Riassunto pubblicato sulla issue $Issue."
}
if ($gate -eq 1) { Say 'Il controllo prestazioni e'' FALLITO: una fase e'' peggiorata. Scrivi a Claude.' }
else { Say "Fatto. File in $runDir" }
exit $(if ($gate -eq 1) { 10 } else { 0 })
