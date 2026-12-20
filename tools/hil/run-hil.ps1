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

  Exit code: 0 done (gate passed, noisy, or no baseline yet); 10 performance gate failed;
  2 wrong parameters (1 when PowerShell itself rejects one); 3 setup, device or run problem (the
  message says what to do).

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -NoPost -SkipBuild

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14 -Pattern scripted -Seconds 120
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('usb', 'wifi')][string]$Transport,
    # The milestone's tracking issue (M1: 14). Required unless -NoPost.
    [int]$Issue = 0,
    [switch]$NoPost,
    [ValidateRange(10, 3600)][int]$Seconds = 60,
    # Engine test pattern: gpu-bars (always moving) or scripted (moving 10 s / still 10 s, per-phase summary);
    # desktop: no pattern, the virtual monitor's real desktop (M1-9; frames only while something on it moves; not gated).
    [ValidateSet('gpu-bars', 'scripted', 'desktop', IgnoreCase = $false)][string]$Pattern = 'gpu-bars',
    # How long to wait for the PC to become idle (bench_ok) before measuring anyway as NOISY.
    [ValidateRange(0, 240)][int]$WaitIdleMinutes = 30,
    # Engine listening address ip:port, e.g. the USB tethering adapter's IPv4 with :47800. Default: the engine's own choice.
    [string]$Bind,
    [switch]$SkipBuild,
    # Store this run's percentiles in bench/baseline.json (valid runs only); merge it by PR.
    [switch]$UpdateBaseline
)

$ErrorActionPreference = 'Stop'
$Repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
Set-Location $Repo

$BenchFrames = 2400   # 20 s at 120 fps per mode
$BenchBytes = 52000   # about 50 Mbit/s at 120 fps
$PairTimeoutSec = 300 # the pairing code is valid 5 minutes
$WarmupSec = 2        # vetro-hil leaves the first 2 s of a session out of the stages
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

function Get-Guard {
    $text = & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $Repo 'tools\idle-guard.ps1') | Out-String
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

# ---- 1. Checks that need no build ---------------------------------------------------------
if ($UpdateBaseline -and $Pattern -cne 'gpu-bars') { Stop-Run 2 'La base di confronto (-UpdateBaseline) si misura solo con -Pattern gpu-bars: togli uno dei due.' }
if (-not $NoPost -and $Issue -le 0) { Stop-Run 2 'Manca -Issue (il numero della issue di tappa, per la M1 e'' 14), oppure usa -NoPost.' }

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

if (-not $SkipBuild -and -not (@(& rustup target list --installed) -contains 'aarch64-linux-android')) {
    Stop-Run 3 'Manca il pezzo di Rust per compilare per il tablet. Una volta sola esegui: rustup target add aarch64-linux-android'
}

# ---- 2. Build -----------------------------------------------------------------------------
if (-not $SkipBuild) {
    Say 'Compilo motore, analisi e banco di prova (puo'' volerci qualche minuto).'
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

# ---- 4. Wait until the PC is idle ---------------------------------------------------------
Say 'Da ora NON toccare il PC (mouse e tastiera): la misura vale solo se il PC e'' fermo da 10 minuti, in carica e con la CPU sotto il 20 %. Il tablet puoi toccarlo.'
$deadline = (Get-Date).AddMinutes($WaitIdleMinutes)
while ($true) {
    $g = Get-Guard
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
if ($uri -notmatch '^vetro://pair\?[A-Za-z0-9=&%._:-]+$') { Stop-Engine; Stop-Run 3 'Il motore ha stampato un codice di abbinamento inatteso.' }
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
    Stop-Run 3 'Il tablet non si e'' collegato entro 5 minuti. Controlla che PC e tablet siano sulla stessa rete (Wi-Fi Privata) e rilancia.'
}
Say "Collegato. Misuro per $Seconds secondi."
$ended = Read-Engine ($Seconds + $WarmupSec) '(ended|EXITED)'
Stop-Engine
if ($ended) { Stop-Run 3 'La sessione si e'' chiusa durante la misura: guarda engine.log e scrivi a Claude.' }

$guardEnd = Join-Path $runDir 'guard-end.json'
(Get-Guard).Text | Out-File -Encoding utf8 $guardEnd

# ---- 7. Analyse and post ------------------------------------------------------------------
$commit = (& git rev-parse --short HEAD | Out-String).Trim()
if (& git status --porcelain) { $commit += '-dirty' }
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
