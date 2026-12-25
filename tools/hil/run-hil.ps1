<#
.SYNOPSIS
  One HIL run (ARCHITECTURE section 11, ADR-0012 amended by ADR-0018): build, install, measure with
  the real tablet, gate against bench/baseline.json, post the Markdown summary to the milestone's
  tracking issue. -UpdateBaseline measures five runs and writes the baseline; -Confirm reruns a first
  failure.

.DESCRIPTION
  Steps: check the tablet, adb, gh and FFmpeg; build the engine, the analyser, the loopback bench
  (PC and tablet) and the APK, each only when tools/idle-guard.ps1 says no pause; install the APK
  and push the bench; wait until the PC is idle (bench_ok); run the ADR-0006 loopback bench on the
  PC and on the tablet, and with -TransportProbe the cross-device probe between them; start the
  engine with the GPU test pattern (-Pattern) and a pairing code, open the
  code on the tablet (the owner taps Pair); measure for -Seconds; stop the engine; check the
  machine again; record run.json (commit, pattern, setup); analyse; post.

  A run that is not bench_ok at both checks is NOISY: the summary says so and nothing is gated.
  The setup fields are read only: Windows build and UBR, GPU driver, the tablet's Android version
  and build fingerprint, and on Wi-Fi the tablet's band and frequency (adb shell cmd wifi status).
  No network name, serial number or address.
  Messages are in Italian for the owner. Files go to bench/hil/raw/<time>/ (git-ignored). The
  pairing code is passed to adb in memory and never written to a file or a log.

  Builds use the MSVC toolchain of rust-toolchain.toml's channel unless RUSTUP_TOOLCHAIN is set
  (rustup has no host field, so a gnu default host would otherwise build for gnu, #108); a
  missing toolchain or target stops the run with the owner's one-time command. -Transport usb binds
  the engine to the USB tethering adapter (found, or checked when -Bind names it) and stops when
  there is none, so a USB run never goes over Wi-Fi.

  Exit code: 0 done (gate passed, flaky, noisy, not gated, or baseline written); 10 performance
  gate failed, confirmed by the rerun; 11 rerun needed (a first failure: rerun with -Confirm; an
  incomplete run or a stale baseline: the message says what to do); 2 wrong parameters (1 when
  PowerShell itself rejects one); 3 setup, device or run problem (the message says what to do).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -NoPost -SkipBuild

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14 -Pattern scripted -Seconds 120

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14 -Confirm

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14 -UpdateBaseline

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -SelfTest

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -NoPost -Pattern desktop -MoveWindow
#>
[CmdletBinding(DefaultParameterSetName = 'Run')]
param(
    [Parameter(ParameterSetName = 'Run', Mandatory)][ValidateSet('usb', 'wifi')][string]$Transport,
    # The tablet's model. Other Android devices may stay attached: only this model is ever used.
    [ValidateNotNullOrEmpty()][string]$Device = 'SM-X906B',
    # The milestone's tracking issue (M1: 14). Required unless -NoPost.
    [int]$Issue = 0,
    [switch]$NoPost,
    # ADR-0018: gate runs last 120 s (about 14 400 frames at 120 fps, 144 behind the p99).
    [ValidateRange(10, 3600)][int]$Seconds = 120,
    # ADR-0006: seconds of the cross-device probe, QUIC against raw UDP from the PC to the tablet (README); 0: no probe.
    [ValidateRange(0, 1200)][int]$TransportProbe = 0,
    # Engine test pattern: gpu-bars (always moving) or scripted (moving 10 s / still 10 s, per-phase summary);
    # desktop: no pattern, the virtual monitor's real desktop (M1-9; frames only while something on it moves; not gated).
    # gpu-noise: like gpu-bars, but it fills the bitrate, so rate control has something to act on (#184; not gated).
    [ValidateSet('gpu-bars', 'gpu-noise', 'scripted', 'desktop', IgnoreCase = $false)][string]$Pattern = 'gpu-bars',
    # With -Pattern desktop: the harness moves a window of its own on the virtual monitor (10 s moving, 10 s still;
    # DeskMover.cs, #103), so nobody has to drag one. It never touches other windows, the mouse or the focus.
    [switch]$MoveWindow,
    # How long to wait for the PC to become idle (bench_ok) before measuring anyway as NOISY.
    [ValidateRange(0, 240)][int]$WaitIdleMinutes = 30,
    # Engine listening address ip:port. Wi-Fi default: the engine's own choice. USB: must be the
    # tethering adapter's IPv4; left out, the script finds it and uses port 47800.
    [string]$Bind,
    [switch]$SkipBuild,
    # Measure five gpu-bars runs (one Pair tap each) and write bench/baseline.json from them; merge it by PR.
    [switch]$UpdateBaseline,
    # Rerun the newest first failure (bench\hil\raw\*\failing.json) once, on the same commit.
    [switch]$Confirm,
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
$BaselineRuns = 5     # ADR-0018: a baseline is five valid, complete runs of one commit
$BaselineTries = 8    # sessions at most before giving up on five good ones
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

# The USB tethering adapters among $Nics (Description, Up, Index, Alias, Profile, IPv4) that have a
# usable address; link-local 169.254/16 means tethering is on but DHCP has not answered yet.
function Select-Tether($Nics) {
    foreach ($n in @($Nics)) {
        $ips = @($n.IPv4 | Where-Object { $_ -and $_ -notlike '169.254.*' })
        if ($n.Up -and $n.Description -match $TetherDriver -and $ips.Count) {
            [pscustomobject]@{ Index = $n.Index; Alias = $n.Alias; Profile = $n.Profile; IPv4 = $ips }
        }
    }
}

# ADR-0023: on a Public tethering network the engine needs the owner's one-time rule. $Rules are
# Get-EngineRules objects for the engine the run starts. 'ok' when an enabled inbound Allow rule
# covers Public, UDP, the adapter $Alias and the tablet (LocalSubnet or Any); 'blocked' when an
# enabled inbound Block rule covers Public, UDP and the adapter (Block wins in Windows Firewall);
# 'missing' otherwise. Pure, so -SelfTest covers it without touching the firewall.
function Test-TetherRule($Rules, [string]$Alias) {
    $hits = @(@($Rules | Where-Object { $_ }) | Where-Object {
            $_.Enabled -and $_.Direction -eq 'Inbound' -and ($_.Profile -eq 'Any' -or $_.Profile -match 'Public') -and
            ($_.Protocol -eq 'UDP' -or $_.Protocol -eq 'Any') -and ($_.Interfaces -contains 'Any' -or $_.Interfaces -contains $Alias) })
    if (@($hits | Where-Object { $_.Action -eq 'Block' }).Count) { return 'blocked' }
    if (@($hits | Where-Object { $_.Action -eq 'Allow' -and ($_.Remote -contains 'Any' -or $_.Remote -contains 'LocalSubnet') }).Count) { return 'ok' }
    'missing'
}

# The firewall rules whose program is $Exe, read only (this script never creates or changes a rule).
function Get-EngineRules([string]$Exe) {
    foreach ($f in @(Get-NetFirewallApplicationFilter -Program $Exe -ErrorAction SilentlyContinue)) {
        $r = $f | Get-NetFirewallRule
        [pscustomobject]@{
            Enabled = ("$($r.Enabled)" -eq 'True'); Direction = "$($r.Direction)"; Action = "$($r.Action)"; Profile = "$($r.Profile)"
            Protocol = "$(($r | Get-NetFirewallPortFilter).Protocol)"
            Interfaces = @(($r | Get-NetFirewallInterfaceFilter).InterfaceAlias)
            Remote = @(($r | Get-NetFirewallAddressFilter).RemoteAddress)
        }
    }
}

# The engine's address for a USB run: -Bind if it is a tethering adapter's IPv4, else the only
# tethering address with port 47800. On a Public network the engine $Exe needs the ADR-0023 rule
# among $Rules (Get-EngineRules). Throws the owner's Italian message otherwise.
function Resolve-UsbBind([string]$Bind, $Tethers, $Rules, [string]$Exe) {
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
    # The firewall prompt's rule is for Private networks only (ARCHITECTURE section 8), and each tethering
    # session is a new Public network (ADR-0023). No profile yet: Windows is still identifying the network.
    if (-not $t[0].Profile) {
        throw "Windows sta ancora riconoscendo la rete del Tethering USB. Aspetta qualche secondo e rilancia."
    }
    if ($t[0].Profile -ne 'Private') {
        switch (Test-TetherRule $Rules $t[0].Alias) {
            'blocked' { throw "Una regola del firewall di Windows blocca il motore di Vetro sulle reti pubbliche (di solito perche' la finestra del firewall e' stata chiusa o annullata), quindi il cavo non funziona. Scrivilo a Claude." }
            'missing' {
                # #125: no firewall rules for worktree builds; a USB run uses the main checkout's engine.
                if ($Exe -match '\\\.claude\\worktrees\\') { throw "Windows tratta la rete del Tethering USB come Pubblica e la regola del firewall vale solo per il motore della cartella principale del progetto. Lancia la prova via cavo solo dalla cartella principale del progetto, non da una copia di lavoro di Claude (.claude\worktrees). Non serve nessuna regola nuova." }
                $q = { param($v) "'" + ($v -replace "'", "''") + "'" }
                throw "Windows tratta la rete del Tethering USB come Pubblica e il firewall blocca il tablet. Una volta sola (GUIDA, sezione 14 quater): apri PowerShell come amministratore, esegui: New-NetFirewallRule -DisplayName 'Vetro (cavo USB)' -Direction Inbound -Action Allow -Protocol UDP -Program $(& $q $Exe) -Profile Public -InterfaceAlias $(& $q $t[0].Alias) -RemoteAddress LocalSubnet  e rilancia."
            }
        }
    }
    $Bind
}

# A Wi-Fi run must not go over the cable: since M1-14 the engine lists the tethering address
# first and the app dials it. Throws the owner's Italian message when tethering is on.
function Assert-NoTether($Tethers) {
    $all = @(@($Tethers | Where-Object { $_ }) | ForEach-Object { $_.IPv4 })
    if ($all) { throw "Con -Transport wifi il Tethering USB deve essere spento (ora e' acceso: $($all -join ', ')), se no il tablet usa il cavo. Sul tablet apri Impostazioni, cerca `"Tethering USB`", spegnilo e rilancia." }
}

# --ignore-settings always: a run measures its own build's default cap, not one saved in the tray (#216).
function Get-EngineArgs([string]$Pattern, [string]$Telemetry, [string]$Bind) {
    $a = "--ignore-settings --pair --telemetry-out `"$Telemetry`""
    if ($Pattern -cne 'desktop') { $a = "--no-vdd --test-pattern $Pattern $a" }
    if ($Bind) { $a += " --bind $Bind" }
    $a
}

# The device a run uses, from the lines of "adb devices -l": the one of model $Model, never another, also when
# it is the only one attached. ANDROID_SERIAL ($Serial) only tells apart two of that model. Throws the owner's
# Italian message otherwise; it names models, never serial numbers.
function Select-Device([string[]]$Lines, [string]$Model, [string]$Serial) {
    $all = @(foreach ($l in @($Lines)) {
            if ($l -cmatch '^([^\s*].*?)\s+([a-z]+)\s.*\btransport_id:(\d+)\s*$') {
                $d = [pscustomobject]@{ Serial = $Matches[1]; State = $Matches[2]; Id = $Matches[3]; Model = '' }
                if ($l -match '\smodel:(\S+)') { $d.Model = $Matches[1] }
                $d
            }
        })
    if (-not $all) { throw 'Nessun tablet collegato: collega il tablet con il cavo USB (debug USB attivo, GUIDA sezione 14) e rilancia.' }
    $shown = @($all | ForEach-Object {
            if ($_.State -eq 'unauthorized') { 'uno non autorizzato' } elseif ($_.State -ne 'device') { 'uno non pronto' } elseif ($_.Model) { $_.Model } else { 'uno senza modello' }
        }) -join ', '
    # adb writes every character of a model that is no letter or digit as "_", and no model before the PC is authorized.
    $hits = @($all | Where-Object { $_.Model -eq ($Model -replace '[^A-Za-z0-9]', '_') })
    if (-not $hits) { throw "Il tablet non c'e' tra i dispositivi collegati (collegati: $shown) e gli altri non li tocco. Collega il tablet, sbloccalo, premi Consenti se chiede il debug USB e rilancia. Se il tablet e' di un altro modello, aggiungi -Device e il suo modello." }
    if ($Serial) {
        $hits = @($hits | Where-Object { $_.Serial -ceq $Serial })
        if (-not $hits) { throw "La variabile ANDROID_SERIAL indica un dispositivo che non e' il tablet o non e' collegato (collegati: $shown): togli la variabile (in questa finestra: Remove-Item Env:ANDROID_SERIAL) e rilancia." }
    }
    if ($hits.Count -gt 1) { throw "Ci sono almeno due dispositivi del modello del tablet (o il tablet due volte, con il cavo e senza fili; collegati: $shown): lasciane collegato uno solo di quel modello e rilancia." }
    if ($hits[0].State -ne 'device') { throw 'Il tablet e'' collegato ma non risponde: stacca e riattacca il suo cavo, sbloccalo, premi Consenti se chiede il debug USB e rilancia.' }
    $hits[0]
}

# Every adb call but the list of devices goes through here: always to the chosen device, and with its
# serial number, which adb writes in its errors, taken out of the output (it reaches files and the summary).
function Invoke-Adb {
    $ErrorActionPreference = 'Continue'
    & $adb -s $serial @args 2>&1 | ForEach-Object { "$_".Replace($serial, '(device)') }
}

# The tablet's Wi-Fi band from "adb shell cmd wifi status": the first "Frequency: <n>MHz" (the
# primary link). Only the number is kept: the same output holds the network name and addresses,
# which never leave this function (bench/baseline.json is public, ADR-0018).
function Get-WifiBand([string[]]$Lines) {
    foreach ($l in @($Lines)) {
        if ($l -match 'Frequency:\s*(\d{4})\s*MHz') {
            $mhz = [int]$Matches[1]
            $band = if ($mhz -ge 2400 -and $mhz -lt 2500) { '2.4 GHz' } elseif ($mhz -ge 4900 -and $mhz -lt 5925) { '5 GHz' } elseif ($mhz -ge 5925 -and $mhz -le 7125) { '6 GHz' } else { $null }
            return [pscustomobject]@{ Band = $band; Mhz = $mhz }
        }
    }
    [pscustomobject]@{ Band = $null; Mhz = $null }
}

# The tablet's IPv4 on the link under test, from "adb shell ip -4 -o addr" ("25: wlan0    inet 192.168.1.30/24 ...").
# Nothing when there is none or more than one. It only goes to the probe, never to the screen or a file.
function Get-TabletIp([string[]]$Lines, [string]$Link) {
    $nic = if ($Link -eq 'usb') { '(?:rndis|ncm|usb)\d+' } else { 'wlan\d+' }
    $ips = @(foreach ($l in @($Lines)) { if ($l -match "^\d+:\s+$nic\s+inet\s+(\d{1,3}(?:\.\d{1,3}){3})/") { $Matches[1] } })
    if ($ips.Count -eq 1) { $ips[0] }
}

# adb names the device in its errors ("device '<serial>' not found").
filter Hide-Serial([string]$Id) { "$_".Replace($Id, '<tablet>') }

function Limit([string]$Text) { if ($Text.Length -gt 120) { $Text.Substring(0, 120) } else { $Text } }

# Dirty means a changed tracked file; untracked files (notes, review checkouts) build nothing here (#115).
function Test-Dirty { [bool](& git status --porcelain --untracked-files=no) }

# ADR-0018 setup, read only: keys make the baseline stale when they change, information is only shown.
function Get-Setup {
    $v = [Environment]::OSVersion.Version
    $cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction SilentlyContinue
    $gpu = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Name) $($_.DriverVersion)" }) -join '; '
    $keys = [ordered]@{
        windows_build   = "$($v.Major).$($v.Minor).$($v.Build)"
        android_version = Limit (Invoke-Quiet { Invoke-Adb shell getprop ro.build.version.release } | Out-String).Trim()
    }
    $info = [ordered]@{
        windows_ubr         = "$($cv.UBR)"
        gpu_driver          = Limit $gpu
        android_fingerprint = Limit (Invoke-Quiet { Invoke-Adb shell getprop ro.build.fingerprint } | Out-String).Trim()
    }
    if ($Transport -eq 'wifi') {
        $w = Get-WifiBand @(Invoke-Quiet { Invoke-Adb shell cmd wifi status })
        $keys['wifi_band'] = "$($w.Band)"
        $info['wifi_frequency_mhz'] = "$($w.Mhz)"
    }
    [ordered]@{ keys = $keys; info = $info }
}

# DeskMover.cs: the window of -MoveWindow.
function Import-Mover { Add-Type -Path (Join-Path $PSScriptRoot 'DeskMover.cs') -ReferencedAssemblies System, System.Core, System.Drawing, System.Windows.Forms }

function Get-Nics {
    foreach ($a in @(Get-NetAdapter)) {
        $p = Get-NetConnectionProfile -InterfaceIndex $a.ifIndex -ErrorAction SilentlyContinue
        [pscustomobject]@{
            Description = $a.InterfaceDescription; Up = ($a.Status -eq 'Up'); Index = $a.ifIndex; Alias = $a.Name
            Profile = $(if ($p) { "$($p.NetworkCategory)" } else { '' })
            IPv4 = @(Get-NetIPAddress -InterfaceIndex $a.ifIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue | ForEach-Object { $_.IPAddress })
        }
    }
}

function Invoke-SelfTest {
    $script:n = 0
    $script:said = @()   # every refusal so far
    function Ok($What, $Cond) { if (-not $Cond) { throw "SelfTest FAILED: $What" }; Write-Host "ok   $What"; $script:n++ }
    function Throws($What, [scriptblock]$Do, $Like) {
        $msg = ''
        try { & $Do | Out-Null } catch { $msg = "$_" }
        $script:said += $msg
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

    function Nic($Desc, $Up, $Index, $Category, $Ip) { [pscustomobject]@{ Description = $Desc; Up = $Up; Index = $Index; Alias = "Ethernet $Index"; Profile = $Category; IPv4 = @($Ip) } }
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
    $exe = 'C:\Users\x\vetro\target\release\vetro-engine.exe'
    function Rule($Action = 'Allow', $Prof = 'Public', $Protocol = 'UDP', $Nic = 'Ethernet 22', $Remote = 'LocalSubnet', $Enabled = $true, $Dir = 'Inbound') {
        [pscustomobject]@{ Enabled = $Enabled; Direction = $Dir; Action = $Action; Profile = $Prof; Protocol = $Protocol; Interfaces = @($Nic); Remote = @($Remote) }
    }
    $prompt = @((Rule -Prof 'Private' -Protocol 'TCP' -Nic 'Any' -Remote 'Any'), (Rule -Prof 'Private' -Nic 'Any' -Remote 'Any'))
    Throws 'a Public tethering network without the rule stops with the exact rule (the 2026-12-21 run)' { Resolve-UsbBind '' (Select-Tether @($ncmPublic)) $prompt $exe } "*New-NetFirewallRule -DisplayName 'Vetro (cavo USB)' -Direction Inbound -Action Allow -Protocol UDP -Program '$exe' -Profile Public -InterfaceAlias 'Ethernet 22' -RemoteAddress LocalSubnet *"
    Ok 'no more Set-NetConnectionProfile advice' ($(try { Resolve-UsbBind '' (Select-Tether @($ncmPublic)) @() $exe } catch { "$_" }) -notlike '*Set-NetConnectionProfile*')
    Ok 'a Public tethering network with the owner''s rule goes on' ((Resolve-UsbBind '' (Select-Tether @($ncmPublic)) ($prompt + (Rule)) $exe) -eq '10.0.0.5:47800')
    Ok 'the rule matches the alias whatever its case, and Any profile, protocol, interface and remote' ((Test-TetherRule @(Rule -Nic 'ETHERNET 22') 'Ethernet 22') -eq 'ok' -and (Test-TetherRule @(Rule -Prof 'Any' -Protocol 'Any' -Nic 'Any' -Remote 'Any') 'Ethernet 22') -eq 'ok' -and (Test-TetherRule @(Rule -Prof 'Private, Public') 'Ethernet 22') -eq 'ok')
    Ok 'no rule, or one for another adapter, Private only, TCP only, disabled, outbound or another remote, is missing' (@(@(@(), @(Rule -Nic 'Ethernet 9'), @(Rule -Prof 'Private'), @(Rule -Protocol 'TCP'), @(Rule -Enabled $false), @(Rule -Dir 'Outbound'), @(Rule -Remote '10.0.0.9')) | Where-Object { (Test-TetherRule $_ 'Ethernet 22') -ne 'missing' }).Count -eq 0)
    Throws 'a Block rule on Public wins over the Allow rule and stops' { Resolve-UsbBind '' (Select-Tether @($ncmPublic)) @((Rule), (Rule -Action 'Block' -Nic 'Any' -Remote 'Any')) $exe } '*blocca il motore*'
    Throws 'a worktree engine without the rule stops, asks for the main folder and prints no rule' { Resolve-UsbBind '' (Select-Tether @($ncmPublic)) $prompt 'C:\Users\x\vetro\.claude\worktrees\agent-1\target\release\vetro-engine.exe' } '*solo dalla cartella principale del progetto*'
    Ok 'the worktree stop has no New-NetFirewallRule line' ($(try { Resolve-UsbBind '' (Select-Tether @($ncmPublic)) @() 'C:\v\.claude\worktrees\a\target\release\vetro-engine.exe' } catch { "$_" }) -notlike '*New-NetFirewallRule*')
    Ok 'a worktree engine with a rule goes on' ((Resolve-UsbBind '' (Select-Tether @($ncmPublic)) @(Rule) 'C:\v\.claude\worktrees\a\target\release\vetro-engine.exe') -eq '10.0.0.5:47800')
    Ok 'a quote in the path or alias is doubled in the command' ($(try { Resolve-UsbBind '' @([pscustomobject]@{ Index = 3; Alias = "Rete d'USB"; Profile = 'Public'; IPv4 = @('10.0.0.6') }) @() "C:\O'Neil\vetro-engine.exe" } catch { "$_" }) -like "*-Program 'C:\O''Neil\vetro-engine.exe'*-InterfaceAlias 'Rete d''USB'*")
    $identifying = Nic 'UsbNcm Host Device' $true 27 '' '192.168.42.30'
    Throws 'a tethering network still being identified asks to wait, not for the admin command' { Resolve-UsbBind '' (Select-Tether @($identifying)) } '*ancora riconoscendo*'
    Ok 'a Wi-Fi run goes on with tethering off' ($null -eq (Assert-NoTether (Select-Tether @($wifi, $apipa, $down))))
    Throws 'a Wi-Fi run stops with tethering on' { Assert-NoTether (Select-Tether @($wifi, $rndis)) } '*spento*192.168.42.10*'
    Throws 'a Public tethering network stops with -Bind too' { Resolve-UsbBind '10.0.0.5:47800' (Select-Tether @($ncmPublic)) @() $exe } "*-InterfaceAlias 'Ethernet 22'*"

    Ok 'the engine always ignores the saved cap' ((Get-EngineArgs 'gpu-bars' 'C:\a b\t.jsonl' '10.0.0.5:47800') -ceq '--no-vdd --test-pattern gpu-bars --ignore-settings --pair --telemetry-out "C:\a b\t.jsonl" --bind 10.0.0.5:47800')
    Ok 'also with the desktop, which keeps the virtual monitor' ((Get-EngineArgs 'desktop' 't' '') -ceq '--ignore-settings --pair --telemetry-out "t"')

    # Which device a run uses, when others are attached too (#25). The lines are those of "adb devices -l".
    $tab = 'SERIALTAB              device product:gts8uxx model:SM_X906B device:gts8u transport_id:3'
    $phone = 'SERIALPHONE            device usb:1-2 product:shiba model:Pixel_8 device:shiba transport_id:4'
    $tabWifi = 'adb-SERIALTAB-a1 (2)._adb-tls-connect._tcp device product:gts8uxx model:SM_X906B device:gts8u transport_id:5'
    $locked = 'SERIALTAB              unauthorized usb:1-1 transport_id:6'
    $offline = 'SERIALTAB              offline usb:1-1 product:gts8uxx model:SM_X906B device:gts8u transport_id:7'
    $head = @('* daemon not running; starting now at tcp:5037', '* daemon started successfully', 'List of devices attached')
    # No model given: this script's own default for -Device.
    function Pick($Lines, $Model = $Device, $Serial) { (Select-Device ($head + $Lines + '') $Model $Serial).Serial }
    Ok 'only the tablet attached: the tablet' ((Pick @($tab)) -eq 'SERIALTAB' -and (Select-Device @($tab) $Device).Id -eq '3')
    Ok 'tablet and phone attached, no parameter: the tablet, in any order' ((Pick @($tab, $phone)) -eq 'SERIALTAB' -and (Pick @($phone, $tab)) -eq 'SERIALTAB')
    Ok '-Device picks another model, with - or _ and in any case' ((Pick @($tab, $phone) 'PIXEL-8') -eq 'SERIALPHONE' -and (Pick @($phone, $tab) 'sm_x906b') -eq 'SERIALTAB')
    Ok 'an unauthorized phone does not stop the tablet' ((Pick @('SERIALPHONE unauthorized transport_id:8', $tab)) -eq 'SERIALTAB')
    Ok 'ANDROID_SERIAL tells apart two of the model' ((Pick @($tab, $tabWifi, $phone) -Serial 'SERIALTAB') -eq 'SERIALTAB' -and (Pick @($tab, $tabWifi) -Serial 'adb-SERIALTAB-a1 (2)._adb-tls-connect._tcp') -like 'adb-*')
    Throws 'only the phone attached: refused' { Pick @($phone) } '*Il tablet non c''e''*collegati: Pixel_8*'
    Throws 'only the phone attached and named by ANDROID_SERIAL: refused' { Pick @($phone) -Serial 'SERIALPHONE' } '*Il tablet non c''e''*collegati: Pixel_8*'
    Throws 'ANDROID_SERIAL naming the phone next to the tablet: refused' { Pick @($tab, $phone) -Serial 'SERIALPHONE' } '*ANDROID_SERIAL*collegati: SM_X906B, Pixel_8*'
    Throws 'ANDROID_SERIAL of an absent device: refused' { Pick @($tab) -Serial 'SERIALOTHER' } '*ANDROID_SERIAL*collegati: SM_X906B*'
    Throws 'no device' { Pick @() } '*Nessun tablet collegato*'
    Throws 'the tablet not authorized (adb gives no model yet), alone' { Pick @($locked) } '*uno non autorizzato*Consenti*'
    Throws 'the tablet not authorized and a phone ready: the phone is not taken' { Pick @($phone, $locked) } '*Pixel_8, uno non autorizzato*Consenti*'
    Throws 'the tablet offline and a phone ready: the phone is not taken' { Pick @($phone, $offline) } '*non risponde*'
    Throws 'part of a model name is no match' { Pick @($tab) 'SM-X906' } '*Il tablet non c''e''*collegati: SM_X906B*'
    Throws 'two devices of the model' { Pick @($tab, $phone, $tabWifi) } '*almeno due*'
    Ok 'no refusal holds a serial number' ($script:said.Count -gt 10 -and -not ($script:said -match 'SERIAL(TAB|PHONE|OTHER)'))
    # A stand-in for adb that answers with its arguments, as adb's own errors do.
    $adb = { "error: device '$($args[1])' not found, after $($args[0]) $($args[2..9])"; Write-Error "device '$($args[1])' offline" }
    $serial = 'SERIALTAB'
    $said = @(Invoke-Quiet { Invoke-Adb shell getprop x })
    Ok "every adb call names the device and hides its serial number ($said)" ($said.Count -eq 2 -and $said[0] -eq "error: device '(device)' not found, after -s shell getprop x" -and -not ($said -match $serial))
    Ok 'no adb call escapes the chosen device: only the list goes without -s' (-not [regex]::IsMatch([IO.File]::ReadAllText($PSCommandPath), '&\s*\$adb\s+(?!-s \$serial |devices -l)'))

    $status = @('Wifi is enabled', '==== Primary ClientModeManager instance ====', 'Wifi is connected to "x"',
        'WifiInfo: SSID: "x", BSSID: 00:00:00:00:00:00, Wi-Fi standard: 11ax, Link speed: 1200Mbps, Frequency: 5180MHz, Net ID: 0')
    $w = Get-WifiBand $status
    Ok 'Wi-Fi band read from the tablet: 5180 MHz is 5 GHz, and only the number is kept' ($w.Band -eq '5 GHz' -and $w.Mhz -eq 5180 -and @($w.PSObject.Properties).Count -eq 2)
    Ok 'Wi-Fi bands: 2437 MHz is 2.4 GHz, 5885 is 5 GHz, 5955 is 6 GHz' ((Get-WifiBand @('Frequency: 2437MHz')).Band -eq '2.4 GHz' -and (Get-WifiBand @('Frequency: 5885MHz')).Band -eq '5 GHz' -and (Get-WifiBand @('Frequency: 5955MHz')).Band -eq '6 GHz')
    $w = Get-WifiBand @('Wifi is enabled', 'Wifi is not connected')
    Ok 'tablet not on Wi-Fi: no band' ($null -eq $w.Band -and $null -eq $w.Mhz)
    $addr = @('1: lo    inet 127.0.0.1/8 scope host lo\       valid_lft forever', '25: wlan0    inet 192.168.1.30/24 brd 192.168.1.255 scope global wlan0\       valid_lft forever',
        '31: rndis0    inet 192.168.42.129/24 brd 192.168.42.255 scope global rndis0\       valid_lft forever')
    Ok 'the probe goes to the tablet''s address on the link under test' ((Get-TabletIp $addr 'wifi') -eq '192.168.1.30' -and (Get-TabletIp $addr 'usb') -eq '192.168.42.129')
    Ok 'no address, or two on the same kind of link: no probe' (-not (Get-TabletIp $addr[0, 1] 'usb') -and -not (Get-TabletIp ($addr + '26: wlan1    inet 192.168.1.31/24 scope global wlan1') 'wifi'))
    Ok 'an adb error goes to a file without the serial' (("adb.exe: device 'R52T0000ABC' not found" | Hide-Serial 'R52T0000ABC') -eq "adb.exe: device '<tablet>' not found")
    Ok 'a long setup value is cut to 120 characters' ((Limit ('x' * 200)).Length -eq 120 -and (Limit 'abc') -eq 'abc')

    # #115 (PR #116): an untracked file is no "-dirty" commit; a changed tracked file is. A scratch repository.
    $scratch = Join-Path ([IO.Path]::GetTempPath()) "vetro-hil-selftest-$PID"
    New-Item -ItemType Directory -Force $scratch | Out-Null
    Push-Location $scratch
    try {
        Invoke-Quiet { & git init -q; & git -c user.name=t -c user.email=t@t commit -q --allow-empty -m t }
        Set-Content -Path (Join-Path $scratch 'notes.txt') -Value 'x'
        Ok 'an untracked file does not make the commit dirty (#115)' (-not (Test-Dirty))
        Invoke-Quiet { & git add notes.txt; & git -c user.name=t -c user.email=t@t commit -q -m n }
        Set-Content -Path (Join-Path $scratch 'notes.txt') -Value 'y'
        Ok 'a changed tracked file makes the commit dirty' (Test-Dirty)
    } finally {
        Pop-Location
        Remove-Item -Recurse -Force $scratch
    }

    # -MoveWindow (#103): which monitor, where the window goes, and when.
    Import-Mover
    function Monitor($Id, $X, $Y, $W, $H) { New-Object Vetro.Display -Property @{ Id = $Id; Name = "\\.\DISPLAY$X"; Hz = 120; Bounds = (New-Object System.Drawing.Rectangle $X, $Y, $W, $H) } }
    function Virtual { $v = [Vetro.Display]::Virtual([Vetro.Display[]]$args); if ($v) { $v.Name } else { 'none' } }
    $panel = Monitor 'PCI\VEN_8086&DEV_46A6' 0 0 1920 1080
    $second = Monitor 'PCI\VEN_8086&DEV_46A6' -1920 0 1920 1080
    $vdd = Monitor 'root\mttvdd' 1920 -300 2960 1848
    Ok 'the virtual monitor is found by its driver, whatever the order' ((Virtual $panel $second $vdd) -eq $vdd.Name -and (Virtual $vdd $panel) -eq $vdd.Name)
    Ok 'the virtual monitor alone (lid closed) is found' ((Virtual $vdd) -eq $vdd.Name)
    Ok 'only the owner''s monitors: none, not the second one' ((Virtual $panel $second) -eq 'none')
    Ok 'a virtual monitor that copies the panel (Duplicate) is refused' ((Virtual $panel (Monitor 'Root\MttVDD' 0 0 1920 1080)) -eq 'none')
    Ok 'two virtual monitors are refused' ((Virtual $vdd (Monitor 'Root\MttVDD' 9000 0 1920 1080)) -eq 'none')
    foreach ($b in $vdd.Bounds, (New-Object System.Drawing.Rectangle -800, 50, 800, 1280)) {
        $outside = $stuck = $stillMoves = $lateMoves = 0
        $was = [Vetro.MotionPath]::At($b, 0)
        for ($i = 1; $i -lt 120 * 60; $i++) {   # one minute at 120 Hz
            $us = [long]($i * 1e6 / 120)
            $r = [Vetro.MotionPath]::At($b, [Vetro.MotionPath]::MovedSeconds($us))
            $into = $us % 20000000
            if (-not $b.Contains($r)) { $outside++ }
            if ($into -lt 9950000 -and $into -gt 50000 -and $r -eq $was) { $stuck++ }
            if ($into -ge 10000000 -and $r -ne $was) { $stillMoves++ }
            if ($us -ge 20000000 -and $into -lt 40000 -and $r -ne $was) { $lateMoves++ }
            $was = $r
        }
        Ok "the window stays inside $b, moves in every frame of a moving phase and never in a still one" (($outside + $stuck + $stillMoves + $lateMoves) -eq 0)
    }
    Ok 'a window that never moved, or moved less than once per refresh, makes the run unusable' (
        -not [Vetro.MotionPath]::Enough(0, 120, 0) -and -not [Vetro.MotionPath]::Enough(0, 120, 120) -and
        -not [Vetro.MotionPath]::Enough(7000, 120, 120) -and [Vetro.MotionPath]::Enough(7200, 120, 120) -and [Vetro.MotionPath]::Enough(8900, 120, 120))
    # 120 s of steps, none from $From to $To (seconds): the longest pause the mover would record.
    function Get-Pause($From, $To) {
        $p = New-Object Vetro.Pauses
        for ($i = 1; $i -lt 150 * 120; $i++) { if ($i -lt 150 * $From -or $i -gt 150 * $To) { $p.Add([long]($i * 1e6 / 150)) } }
        $p.Add(120000000)
        $p
    }
    $good, $short, $long, $phase, $end = (Get-Pause 0 0), (Get-Pause 43 43.9), (Get-Pause 43 44.1), (Get-Pause 40 50), (Get-Pause 105 120)
    Ok "a good run: the planned still phases are no pause ($($good.Longest) s)" (-not $good.TooLong -and $good.Longest -lt 0.02)
    Ok "a pause of 0.9 s is recorded and accepted ($($short.Longest) s from $($short.Start) s)" (-not $short.TooLong -and $short.Longest -gt 0.89 -and [math]::Abs($short.Start - 43) -lt 0.02)
    Ok "a pause of 1.1 s is refused ($($long.Longest) s from $($long.Start) s)" ($long.TooLong -and $long.Longest -lt 1.13 -and [math]::Abs($long.Start - 43) -lt 0.02)
    Ok "one whole moving phase without a move is refused, though the average is enough ($($phase.Longest) s)" ($phase.TooLong -and $phase.Longest -gt 9.8 -and $phase.Longest -lt 10 -and [Vetro.MotionPath]::Enough(7450, 120, 120))
    Ok "a window that stops for good is refused ($($end.Longest) s from $($end.Start) s)" ($end.TooLong -and $end.Longest -gt 4.9 -and $end.Longest -lt 5)
    # The window itself, only on a CI runner: a developer's own monitors must never show it.
    if ($env:GITHUB_ACTIONS) {
        $on = [Vetro.Display]::All()[0]
        $file = Join-Path ([IO.Path]::GetTempPath()) "vetro-hil-mover-$PID.jsonl"
        $line = { param($us) '{"type":"host_frame","session":3,"frame_id":1,"keyframe":false,"capture_us":' + $us + ',"encode_start_us":1}' + "`n" }
        # Stands for the engine; like it, without a console window (which would take the focus).
        function Start-Sleeper {
            [System.Diagnostics.Process]::Start((New-Object System.Diagnostics.ProcessStartInfo 'powershell', '-NoProfile -Command Start-Sleep 600' -Property @{ UseShellExecute = $false; CreateNoWindow = $true }))
        }
        # Waits for what the next check needs, however slow the runner is, and returns the seconds it took. The
        # limit only ends a test that hangs: the check after it then fails and prints the state.
        function Wait-Until([scriptblock]$Done) {
            $t = [System.Diagnostics.Stopwatch]::StartNew()
            while (-not (& $Done) -and $t.Elapsed.TotalSeconds -lt 60) { Start-Sleep -Milliseconds 20 }
            [math]::Round($t.Elapsed.TotalSeconds, 2)
        }
        $child = Start-Sleeper
        try {
            [IO.File]::WriteAllText($file, (& $line 100) + '{"type":"host_fr')
            $front = [Vetro.DeskMover]::Foreground()
            $m = New-Object Vetro.DeskMover $on, $child.Handle, $file, 300
            $late = Wait-Until { $m.Moves -gt 0 -or -not $m.Running }
            $at = [Vetro.DeskMover]::Where($m.Window)
            $null = Wait-Until { [Vetro.DeskMover]::Where($m.Window) -ne $at }
            $then = [Vetro.DeskMover]::Where($m.Window)
            Ok "the window moves inside its monitor ($at, then $then, in $($on.Bounds); first move after $late s, $($m.Moves) moves) $($m.Problem)" ($on.Bounds.Contains($at) -and $on.Bounds.Contains($then) -and $at -ne $then -and $at.Width -eq [int][math]::Floor($on.Bounds.Width / 2) -and $then.Size -eq $at.Size)
            $now = [Vetro.DeskMover]::Foreground()
            Ok "it does not take the focus (before: $front, now: $now; the window: $($m.Window) of process $PID)" ($now -eq $front)
            Ok 'no frame after the first move: no start' ($m.Running -and -not $m.ReadStart())
            $m.Stop()
            Ok "it closes when told $($m.Problem)" (-not $m.Problem -and [Vetro.DeskMover]::Where($m.Window).IsEmpty)
            $m = New-Object Vetro.DeskMover $on, $child.Handle, $file, 3
            $null = Wait-Until { $m.Moves -gt 0 -or -not $m.Running }
            [IO.File]::AppendAllText($file, 'ame","session":3,"capture_us":150}' + "`n" + (& $line 200) + (& $line 300))
            $null = Wait-Until { -not $m.Running }
            Ok "it closes after its time ($($m.Moves) moves in $($m.Seconds) s, $($m.CpuPercent) % of one processor; longest pause $($m.Pauses.Longest) s) $($m.Problem)" (-not $m.Running -and -not $m.Problem -and $m.Seconds -eq 3 -and $m.Moves -gt 0 -and $m.Pauses.Longest -gt 0 -and [Vetro.DeskMover]::Where($m.Window).IsEmpty)
            Ok 'the phases start at the first frame after the first move' ($m.ReadStart() -and $m.Session -eq 3 -and $m.StartUs -eq 200)
            $m = New-Object Vetro.DeskMover $on, $child.Handle, $file, 300
            $null = Wait-Until { $m.Moves -gt 0 -or -not $m.Running }
            $child.Kill()
            $null = Wait-Until { -not $m.Running }
            Ok "it closes when the engine exits $($m.Problem)" (-not $m.Running -and -not $m.Problem -and $m.Moves -gt 0 -and [Vetro.DeskMover]::Where($m.Window).IsEmpty)
            $child = Start-Sleeper
            $wrong = Monitor 'Root\MttVDD' $on.Bounds.X $on.Bounds.Y $on.Bounds.Width $on.Bounds.Height
            $m = New-Object Vetro.DeskMover $wrong, $child.Handle, $file, 300
            $null = Wait-Until { -not $m.Running }
            Ok "it stops when the monitor under it is another one ($($m.Problem))" (-not $m.Running -and $m.Problem -and $m.Moves -eq 0)
        } finally {
            if (-not $child.HasExited) { $child.Kill() }
            Remove-Item -Force $file -ErrorAction SilentlyContinue
        }
    }

    # The validity checks depend on idle-guard.ps1's policy and CPU averaging (#115).
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $Repo 'tools\idle-guard.ps1') -SelfTest | Out-Null
    Ok 'idle-guard.ps1 -SelfTest passes (policy and CPU averaging)' ($LASTEXITCODE -eq 0)

    # This PC, read only: what a run would pick now. Informational, never fails.
    try {
        $tc = if ($env:RUSTUP_TOOLCHAIN) { $env:RUSTUP_TOOLCHAIN } else { Get-MsvcToolchain $toml }
        Write-Host "this PC: builds would use $tc (installed: $(Test-ToolchainInstalled $tc @(Invoke-Quiet { & rustup toolchain list })))"
    } catch { Write-Host "this PC: toolchain not checked: $_" }
    try { Write-Host "this PC: -Transport usb would bind $(Resolve-UsbBind '' (Select-Tether (Get-Nics)) (Get-EngineRules $EngineExe) $EngineExe)" }
    catch { Write-Host "this PC: -Transport usb would stop: $_" }
    # LastIndexOf: this test's own text comes first.
    $src = [IO.File]::ReadAllText($PSCommandPath)
    $loop, $stop, $start = @('for ($attempt = 1;', 'am force-stop dev.vetro.app', '$engine = [System.Diagnostics.Process]::Start($psi)') | ForEach-Object { $src.LastIndexOf($_) }
    Ok 'every pass closes the app before it starts the engine (#128)' (0 -lt $loop -and $loop -lt $stop -and $stop -lt $start)
    Write-Host "SelfTest passed ($script:n cases)."
}
if ($SelfTest) { Invoke-SelfTest; exit 0 }

# ---- 1. Checks that need no build ---------------------------------------------------------
if ($MoveWindow) {
    if ($Pattern -cne 'desktop') { Stop-Run 2 '-MoveWindow serve solo con -Pattern desktop: aggiungilo, oppure togli -MoveWindow.' }
    Import-Mover
}
if ($UpdateBaseline -and $Pattern -cne 'gpu-bars') { Stop-Run 2 'La base di confronto (-UpdateBaseline) si misura solo con -Pattern gpu-bars: togli uno dei due.' }
if ($UpdateBaseline -and $Confirm) { Stop-Run 2 '-UpdateBaseline e -Confirm non vanno insieme: togli uno dei due.' }
$commit = (& git rev-parse --short HEAD | Out-String).Trim()
if (Test-Dirty) { $commit += '-dirty' }
if ($UpdateBaseline -and $commit -like '*-dirty') { Stop-Run 2 'La base di confronto si misura solo su un commit pulito: ci sono modifiche non salvate (git status). Scrivi a Claude.' }
$ConfirmFile = $null
if ($Confirm) {
    $ConfirmFile = Get-ChildItem (Join-Path $Repo 'bench\hil\raw\*\failing.json') -ErrorAction SilentlyContinue | Sort-Object FullName | Select-Object -Last 1
    if (-not $ConfirmFile) { Stop-Run 2 'Con -Confirm serve una prima prova fallita, ma non ne trovo: togli -Confirm.' }
    $ConfirmFile = $ConfirmFile.FullName
}
if (-not $NoPost -and $Issue -le 0) { Stop-Run 2 'Manca -Issue (il numero della issue di tappa, per la M1 e'' 14), oppure usa -NoPost.' }
# Without this a "usb" run is only a label: the engine and the pairing URI would use the Wi-Fi address (#108).
if ($Transport -eq 'usb') {
    try { $Bind = Resolve-UsbBind $Bind (Select-Tether (Get-Nics)) (Get-EngineRules $EngineExe) $EngineExe } catch { Stop-Run 3 $_.Exception.Message }
    Say "Tethering USB trovato: il motore ascoltera' su $Bind."
} else {
    try { Assert-NoTether (Select-Tether (Get-Nics)) } catch { Stop-Run 3 $_.Exception.Message }
}

$adb = (Get-Command adb -ErrorAction SilentlyContinue).Source
if (-not $adb -and $env:ANDROID_HOME) { $adb = Join-Path $env:ANDROID_HOME 'platform-tools\adb.exe' }
if (-not $adb -or -not (Test-Path $adb)) { Stop-Run 3 'adb non trovato. Serve Android Studio (platform-tools): vedi GUIDA sezione 14.' }

try { $chosen = Select-Device @(Invoke-Quiet { & $adb devices -l }) $Device $env:ANDROID_SERIAL } catch { Stop-Run 3 $_.Exception.Message }
$serial = $chosen.Serial   # used for adb -s only; never printed or posted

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
    & cargo build --release -j $jobs -p vetro-transport --features test-util --example loopback_bench; Assert-Native 'La compilazione del banco di prova'
    $jobs = Wait-BuildSlot
    & cargo ndk -t arm64-v8a build --release -j $jobs -p vetro-transport --features test-util --example loopback_bench; Assert-Native 'La compilazione del banco di prova per il tablet'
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
    # -t: adb's number for this attachment, so the command cannot reach another device.
    Stop-Run 3 "Sul tablet c'e' una Vetro firmata in un altro modo. Una volta sola, senza staccare il cavo: `"adb -t $($chosen.Id) uninstall dev.vetro.app`" (cancella gli abbinamenti salvati nel tablet), poi rilancia."
}
if ($out -notmatch 'Success') { Stop-Run 3 "Installazione dell'app non riuscita. Sblocca il tablet e accetta eventuali richieste, poi rilancia." }
Invoke-Quiet { Invoke-Adb push $TabletBench $DeviceBench } | Out-Null; Assert-Native 'La copia del banco di prova sul tablet'
Invoke-Adb shell chmod 755 $DeviceBench; Assert-Native 'Il permesso al banco di prova'
$model = (Invoke-Adb shell getprop ro.product.model | Out-String).Trim()
if ($TransportProbe) {
    $tabletIp = Get-TabletIp @(Invoke-Quiet { Invoke-Adb shell 'ip -4 -o addr' }) $Transport
    if (-not $tabletIp) { Stop-Run 3 "Con -TransportProbe devo mandare dati al tablet, ma non trovo il suo indirizzo: controlla che sia collegato ($Transport) e rilancia." }
}

Say 'Da ora NON toccare il PC (mouse e tastiera): la misura vale solo se il PC e'' fermo da 10 minuti, in carica e con la CPU sotto il 20 %. Il tablet puoi toccarlo.'
if ($UpdateBaseline) { Say "Base di confronto: $BaselineRuns prove di fila, con un tocco su Pair ciascuna." }
$baseDirs = @()
# One session per pass (steps 4 to 7, not indented); -UpdateBaseline loops until five good runs.
for ($attempt = 1; $attempt -le $(if ($UpdateBaseline) { $BaselineTries } else { 1 }); $attempt++) {
$runDir = Join-Path $Repo ("bench\hil\raw\" + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Force $runDir | Out-Null
# Which compiler built this run's binaries (#108); with -SkipBuild that is not known here.
if (-not $SkipBuild) { $rustc | Out-File -Encoding utf8 (Join-Path $runDir 'rustc.txt') }

# ---- 4. Wait until the PC is idle ---------------------------------------------------------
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

# ---- 5. ADR-0006: QUIC vs raw UDP on each device (a baseline's first run only) ------------
if ($attempt -eq 1) {
    Say 'Banco QUIC contro UDP sul PC e sul tablet (circa un minuto e mezzo).'
    Invoke-Quiet { & $HostBench $BenchFrames $BenchBytes 0 } | Out-File -Encoding utf8 (Join-Path $runDir 'bench-pc.txt')
    Invoke-Quiet { Invoke-Adb shell $DeviceBench $BenchFrames $BenchBytes 0 } | Hide-Serial $serial | Out-File -Encoding utf8 (Join-Path $runDir 'bench-tablet.txt')
    if ($TransportProbe) {
        Say "Confronto QUIC e UDP dal PC al tablet (circa $TransportProbe secondi)."
        Invoke-Quiet { Invoke-Adb shell input keyevent KEYCODE_WAKEUP } | Out-Null
        Invoke-Quiet { & $HostBench probe $tabletIp $TransportProbe $BenchBytes $adb -s $serial shell $DeviceBench } | Hide-Serial $serial | Out-File -Encoding utf8 (Join-Path $runDir 'bench-probe.txt')
        if ($LASTEXITCODE -ne 0) { Say 'Il confronto dal PC al tablet non e'' riuscito: il motivo e'' in bench-probe.txt. Vado avanti con la prova.' }
    }
}

# ---- 6. Engine session with the real encoder ----------------------------------------------
$tele = Join-Path $runDir 'telemetry.jsonl'
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $EngineExe
$psi.Arguments = Get-EngineArgs $Pattern $tele $Bind
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$psi.EnvironmentVariables['FFMPEG_DIR'] = $ffmpeg
# An app still streaming from the last run reconnects by itself (#128): it would join this engine
# before the Pair tap, and the tap would then end that session.
Invoke-Quiet { Invoke-Adb shell am force-stop dev.vetro.app } | Out-Null; Assert-Native "La chiusura di Vetro sul tablet"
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
$mover = $motion = $null
try {
if ($MoveWindow) {
    # The engine turns the monitor on and sets its mode after the tablet connects: let it settle.
    $ended = Read-Engine 5 '(ended|EXITED)'
    $on = [Vetro.Display]::Virtual([Vetro.Display]::All())
    if ($ended -or -not $on) {
        Stop-Engine
        Stop-Run 3 'Non trovo il monitor virtuale come schermo a parte (modalita'' Estendi), quindi non apro nessuna finestra: guarda engine.log e scrivi a Claude.'
    }
    Say 'La finestra sul monitor virtuale si muove da sola: non serve toccare niente.'
    $mover = New-Object Vetro.DeskMover $on, $engine.Handle, $tele, $Seconds
}
Say "Collegato. Misuro per $Seconds secondi."
$ended = Read-Engine ($Seconds + $WarmupSec) '(ended|EXITED)'
Stop-Engine
if ($ended) { Stop-Run 3 'La sessione si e'' chiusa durante la misura: guarda engine.log e scrivi a Claude.' }
} finally {
    # Also on Ctrl+C or an error: neither the window nor the engine may stay. After a normal end the
    # engine is already stopped, and this does nothing.
    if ($mover) { $mover.Stop() }
    Stop-Engine
}
if ($mover) {
    if ($mover.Problem) { Stop-Run 3 "La finestra che si muove da sola si e' fermata ($($mover.Problem)): rilancia; se si ripete, scrivi a Claude." }
    $pause = "$([math]::Round($mover.Pauses.Longest, 3)) secondi, dal secondo $([math]::Round($mover.Pauses.Start, 1)) del movimento"
    if ($mover.Pauses.TooLong) {
        Stop-Run 3 "La finestra che si muove da sola si e' bloccata per $pause, mentre doveva muoversi: la prova non vale. Chiudi i programmi pesanti e rilancia; se si ripete, scrivi a Claude."
    }
    if (-not [Vetro.MotionPath]::Enough($mover.Moves, $on.Hz, $mover.Seconds)) {
        Stop-Run 3 "La finestra che si muove da sola e' rimasta ferma troppo a lungo ($($mover.Moves) spostamenti in $([int]$mover.Seconds) secondi): la prova non vale. Chiudi i programmi pesanti e rilancia; se si ripete, scrivi a Claude."
    }
    if (-not $mover.ReadStart()) { Stop-Run 3 'La finestra si e'' mossa, ma il motore non ha mandato immagini: lo schermo del PC era spento o bloccato? Sbloccalo e rilancia.' }
    Say "La finestra si e' mossa $($mover.Moves) volte; pausa piu' lunga mentre doveva muoversi: $pause."
    $motion = [ordered]@{
        session = $mover.Session; start_us = $mover.StartUs; seconds = $mover.Seconds
        refresh_hz = $on.Hz; cpu_percent = $mover.CpuPercent
    }
}

# Stop-Engine waited for the engine to exit; settle 5 s so its teardown (one reading of 57 % in
# run 31) falls outside the 5 s mean that follows (#115).
Start-Sleep -Seconds 5
$guardEnd = Join-Path $runDir 'guard-end.json'
(Get-Guard $GuardCpuSec).Text | Out-File -Encoding utf8 $guardEnd

# ---- 7. Record, analyse and post ----------------------------------------------------------
[ordered]@{
    motion = $motion
    date = (Get-Date -Format 'yyyy-MM-dd HH:mm'); commit = $commit; transport = $Transport
    pattern = $Pattern; device = $model; setup = (Get-Setup)
} | ConvertTo-Json -Depth 4 | Out-File -Encoding utf8 (Join-Path $runDir 'run.json')
$summary = Join-Path $runDir 'summary.md'
$hilArgs = @('--run', $runDir, '--baseline', 'bench\baseline.json', '--warmup-ms', ($WarmupSec * 1000))
if ($ConfirmFile) { $hilArgs += @('--confirm', $ConfirmFile) }
& $HilExe @hilArgs
$gate = $LASTEXITCODE
if ($gate -eq 2) { Stop-Run 3 "L'analisi non e'' riuscita: scrivi a Claude il messaggio qui sopra." }

if (-not $NoPost) {
    & gh issue comment $Issue --body-file $summary; Assert-Native 'La pubblicazione del riassunto'
    Say "Riassunto pubblicato sulla issue $Issue."
}
if (-not $UpdateBaseline) { break }

# Baseline: vetro-hil checks the good runs so far plus this one; with five it writes the file (exit 0).
$tryDirs = @($baseDirs) + $runDir
$baseArgs = @('--write-baseline', 'bench\baseline.json', '--baseline', 'bench\baseline.json', '--warmup-ms', ($WarmupSec * 1000))
foreach ($d in $tryDirs) { $baseArgs += @('--run', $d) }
$baseOut = & $HilExe @baseArgs
$baseCode = $LASTEXITCODE
if ($baseCode -eq 0 -or $baseCode -eq 3) { $baseDirs = $tryDirs }
if ($baseCode -eq 0) {
    $baseSummary = Join-Path $runDir 'baseline-summary.md'
    $baseOut | Out-File -Encoding utf8 $baseSummary
    Get-Content $baseSummary
    if (-not $NoPost) { & gh issue comment $Issue --body-file $baseSummary; Assert-Native 'La pubblicazione della base di confronto' }
    Say "Base di confronto scritta in bench\baseline.json da $BaselineRuns prove: Claude la unisce con una PR."
    exit 0
}
if ($baseCode -eq 3) { Say "Prova valida per la base di confronto: $($baseDirs.Count) di $BaselineRuns. Quando suona, tocca di nuovo Pair." }
else { Say 'Questa prova non vale per la base di confronto (il motivo e'' qui sopra): la ripeto. Quando suona, tocca di nuovo Pair.' }
} # end of the session loop

if ($UpdateBaseline) { Stop-Run 3 "Dopo $BaselineTries prove non ne ho $BaselineRuns valide per la base di confronto: scrivi a Claude." }
switch ($gate) {
    1 { Say 'Il controllo prestazioni e'' FALLITO anche alla seconda prova: una fase e'' peggiorata. Scrivi a Claude.'; exit 10 }
    3 {
        if (Test-Path (Join-Path $runDir 'failing.json')) {
            Say 'Prima prova fallita: serve una seconda prova sullo stesso commit. Rilancia lo stesso comando aggiungendo -Confirm (un altro tocco su Pair).'
        } elseif (Select-String -Quiet -SimpleMatch 'STALE BASELINE' $summary) {
            Say 'La base di confronto e'' da rifare (e'' cambiato Windows, Android o la banda del Wi-Fi): scrivi a Claude, che ti dara'' il comando con -UpdateBaseline.'
        } else {
            Say 'Serve un''altra prova: il motivo e'' nella riga "Gate" qui sopra (prova incompleta). Rilancia lo stesso comando; se si ripete, scrivi a Claude.'
        }
        exit 11
    }
    default { Say "Fatto. File in $runDir"; exit 0 }
}
