<#
.SYNOPSIS
  Prints the machine state and the build/benchmark policy of CLAUDE.md ("Machine etiquette") as one JSON object.

.DESCRIPTION
  Reads: idle time (time since the last keyboard or mouse input), AC power, free physical RAM and CPU load.
  No administrator rights needed. Read-only: changes nothing on the machine.

  Policy (CLAUDE.md):
    owner-active (input in the last 10 min): priority below-normal, at most 8 jobs, pause while free RAM < 3 GB.
    idle (>= 10 min):                        priority normal, all logical CPUs, pause while free RAM < 1 GB.
    bench_ok: idle, on AC power and CPU load < 20 %. Otherwise a benchmark run is marked noisy.

.PARAMETER CpuSeconds
  CPU load is the mean of this many consecutive one-second readings (default 1: one reading, as
  before, for the build checks). The HIL harness passes 5 at both of its validity checks so a
  short spike (the run's own teardown) does not decide bench_ok (#115). Only CPU load depends on it.

.PARAMETER SelfTest
  Checks the policy logic against the expected table and exits (0 = pass, non-zero = fail). Reads no sensors.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\idle-guard.ps1

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\idle-guard.ps1 -SelfTest
#>
[CmdletBinding()]
param(
    [ValidateRange(1, 60)][int]$CpuSeconds = 1,
    [switch]$SelfTest
)

$ErrorActionPreference = 'Stop'

# Thresholds from CLAUDE.md "Machine etiquette".
$IdleThresholdMinutes = 10
$MaxJobsWhenActive    = 8
$RamPauseActiveGb     = 3
$RamPauseIdleGb       = 1
$BenchMaxCpuPct       = 20

if (-not ('VetroNative.Win' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
namespace VetroNative {
    [StructLayout(LayoutKind.Sequential)]
    public struct LASTINPUTINFO { public uint cbSize; public uint dwTime; }

    [StructLayout(LayoutKind.Sequential)]
    public struct SYSTEM_POWER_STATUS {
        public byte ACLineStatus; public byte BatteryFlag; public byte BatteryLifePercent; public byte SystemStatusFlag;
        public uint BatteryLifeTime; public uint BatteryFullLifeTime;
    }

    public static class Win {
        [DllImport("user32.dll")]  public static extern bool GetLastInputInfo(ref LASTINPUTINFO plii);
        [DllImport("kernel32.dll")] public static extern bool GetSystemPowerStatus(out SYSTEM_POWER_STATUS sps);
    }
}
'@
}

function Get-IdlePolicy {
    param(
        [double]$IdleMinutes,
        [bool]$OnAc,
        [double]$FreeRamGb,
        [Nullable[double]]$CpuLoadPct,
        [int]$LogicalCpus
    )
    $active = $IdleMinutes -lt $IdleThresholdMinutes
    if ($active) {
        $mode     = 'owner-active'
        $maxJobs  = [Math]::Min($MaxJobsWhenActive, $LogicalCpus)
        $priority = 'below-normal'
        $pause    = $FreeRamGb -lt $RamPauseActiveGb
    } else {
        $mode     = 'idle'
        $maxJobs  = $LogicalCpus
        $priority = 'normal'
        $pause    = $FreeRamGb -lt $RamPauseIdleGb
    }
    # An unknown CPU load cannot show it is under the limit.
    $benchOk = (-not $active) -and $OnAc -and ($null -ne $CpuLoadPct) -and ($CpuLoadPct -lt $BenchMaxCpuPct)
    [pscustomobject]@{
        mode     = $mode
        max_jobs = [int]$maxJobs
        priority = $priority
        pause    = [bool]$pause
        bench_ok = [bool]$benchOk
    }
}

# Mean of the per-second CPU readings; a missing reading ($null, some VMs report none) is skipped.
function Get-CpuAverage([object[]]$Samples) {
    $vals = @($Samples | Where-Object { $null -ne $_ })
    # No reading at all: $null (CPU unknown), so callers such as Wait-BuildSlot still get their JSON.
    if ($vals.Count -eq 0) { return $null }
    ($vals | Measure-Object -Average).Average
}

function Assert-Policy {
    param($Name, $Policy, $Mode, $MaxJobs, $Priority, $Pause, $BenchOk)
    $ok = ($Policy.mode -eq $Mode) -and ($Policy.max_jobs -eq $MaxJobs) -and ($Policy.priority -eq $Priority) `
          -and ($Policy.pause -eq $Pause) -and ($Policy.bench_ok -eq $BenchOk)
    if (-not $ok) { throw "SelfTest FAILED: $Name -> $($Policy | ConvertTo-Json -Compress)" }
    Write-Host "ok   $Name"
    $script:Passed++
}

function Assert-Cpu($Name, $Actual, $Expected) {
    if ([Math]::Abs($Actual - $Expected) -gt 1e-9) { throw "SelfTest FAILED: $Name -> $Actual (expected $Expected)" }
    Write-Host "ok   $Name"
    $script:Passed++
}

function Invoke-SelfTest {
    $script:Passed = 0
    # Args: idle min, on AC, free RAM GB, CPU %, logical CPUs
    Assert-Policy 'active 5 min, AC, 10 GB, cpu 50, 16 cpus' `
        (Get-IdlePolicy 5 $true 10 50 16) 'owner-active' 8 'below-normal' $false $false
    Assert-Policy 'active 5 min, AC, 2.5 GB free -> pause' `
        (Get-IdlePolicy 5 $true 2.5 50 16) 'owner-active' 8 'below-normal' $true $false
    Assert-Policy 'active 9.9 min is still owner-active' `
        (Get-IdlePolicy 9.9 $true 10 5 16) 'owner-active' 8 'below-normal' $false $false
    Assert-Policy 'active with 4 cpus -> max_jobs 4' `
        (Get-IdlePolicy 0 $true 10 5 4) 'owner-active' 4 'below-normal' $false $false
    Assert-Policy 'idle exactly 10 min, AC, cpu 5 -> bench ok' `
        (Get-IdlePolicy 10 $true 10 5 16) 'idle' 16 'normal' $false $true
    Assert-Policy 'idle 30 min, 2 GB free -> no pause (idle limit is 1 GB)' `
        (Get-IdlePolicy 30 $true 2 5 16) 'idle' 16 'normal' $false $true
    Assert-Policy 'idle 30 min, 0.5 GB free -> pause' `
        (Get-IdlePolicy 30 $true 0.5 5 16) 'idle' 16 'normal' $true $true
    Assert-Policy 'idle 30 min, on battery -> bench not ok' `
        (Get-IdlePolicy 30 $false 10 5 16) 'idle' 16 'normal' $false $false
    Assert-Policy 'idle 30 min, cpu 25 % -> bench not ok' `
        (Get-IdlePolicy 30 $true 10 25 16) 'idle' 16 'normal' $false $false
    Assert-Policy 'idle 30 min, cpu exactly 20 % -> bench not ok' `
        (Get-IdlePolicy 30 $true 10 20 16) 'idle' 16 'normal' $false $false
    # RAM limits are strict (< 3 GB and < 1 GB): exactly at the limit is not paused.
    Assert-Policy 'active exactly 3.0 GB free -> pause false' `
        (Get-IdlePolicy 5 $true 3.0 50 16) 'owner-active' 8 'below-normal' $false $false
    Assert-Policy 'active 2.999 GB free -> pause' `
        (Get-IdlePolicy 5 $true 2.999 50 16) 'owner-active' 8 'below-normal' $true $false
    Assert-Policy 'idle exactly 1.0 GB free -> pause false' `
        (Get-IdlePolicy 30 $true 1.0 5 16) 'idle' 16 'normal' $false $true
    Assert-Policy 'idle 0.999 GB free -> pause' `
        (Get-IdlePolicy 30 $true 0.999 5 16) 'idle' 16 'normal' $true $true
    # Raw values are compared, not rounded ones: 9.96 min rounds to 10.0 but is still owner-active.
    Assert-Policy 'active 9.96 min (rounds to 10.0) is owner-active' `
        (Get-IdlePolicy 9.96 $true 10 5 16) 'owner-active' 8 'below-normal' $false $false

    # CPU averaging (#115): one teardown spike no longer decides; nothing is subtracted.
    Assert-Cpu 'one sample is itself' (Get-CpuAverage @(57)) 57
    Assert-Cpu 'run 31 shape: a 57 % spike among quiet seconds averages under 20 %' (Get-CpuAverage @(57, 5, 4, 6, 5)) 15.4
    Assert-Cpu 'a sustained load stays over 20 %' (Get-CpuAverage @(35, 30, 28, 33, 31)) 31.4
    Assert-Cpu 'a missing reading is skipped, not counted as 0' (Get-CpuAverage @(10, $null, 20)) 15
    if ($null -ne (Get-CpuAverage @($null))) { throw 'SelfTest FAILED: no readings must give $null (CPU unknown)' }
    Write-Host 'ok   no readings at all: CPU unknown ($null), no throw'
    $script:Passed++
    Assert-Policy 'idle 30 min, AC, CPU unknown -> bench not ok' `
        (Get-IdlePolicy 30 $true 10 $null 16) 'idle' 16 'normal' $false $false
    Write-Host "SelfTest passed ($script:Passed cases)."
}

if ($SelfTest) {
    Invoke-SelfTest
    exit 0
}

# Idle time: GetLastInputInfo gives dwTime (ms, 32-bit wrap); Environment.TickCount is the same clock (signed).
$lii = New-Object VetroNative.LASTINPUTINFO
$lii.cbSize = [System.Runtime.InteropServices.Marshal]::SizeOf([type][VetroNative.LASTINPUTINFO])
if (-not [VetroNative.Win]::GetLastInputInfo([ref]$lii)) { throw 'GetLastInputInfo failed' }
$nowMs  = [long][Environment]::TickCount
if ($nowMs -lt 0) { $nowMs += 4294967296 }
$idleMs = $nowMs - [long]$lii.dwTime
if ($idleMs -lt 0) { $idleMs += 4294967296 }

# AC power: ACLineStatus 0 = battery, 1 = AC, 255 = unknown (desktops without battery) -> treated as AC.
$sps = New-Object VetroNative.SYSTEM_POWER_STATUS
if (-not [VetroNative.Win]::GetSystemPowerStatus([ref]$sps)) { throw 'GetSystemPowerStatus failed' }
$onAc = ($sps.ACLineStatus -ne 0)

# Free physical RAM (Win32_OperatingSystem reports KB).
$os         = Get-CimInstance -ClassName Win32_OperatingSystem
$freeGbRaw  = $os.FreePhysicalMemory / 1MB
# CPU load (%, mean over all processors). Each Win32_Processor query takes about 1 s because the
# provider measures LoadPercentage over that second (measured: 1.03-1.05 s per query), so
# back-to-back queries cover -CpuSeconds consecutive seconds, all after this script's own start.
# Averaging rather than waiting for a quiet moment (#115): both HIL checks then mean the same thing
# and the guard needs no knowledge of the caller's processes; a short teardown spike is diluted,
# a load that lasts the window still fails. Nothing is subtracted: the rule stays "CPU < 20 %".
$cpuSamples = for ($i = 0; $i -lt $CpuSeconds; $i++) {
    (Get-CimInstance -ClassName Win32_Processor | Measure-Object -Property LoadPercentage -Average).Average
}
$cpuLoadRaw = Get-CpuAverage @($cpuSamples)
$idleMinutesRaw = $idleMs / 60000

# The policy uses the raw values; rounding is applied only to the printed JSON.
$policy = Get-IdlePolicy -IdleMinutes $idleMinutesRaw -OnAc $onAc -FreeRamGb $freeGbRaw -CpuLoadPct $cpuLoadRaw -LogicalCpus ([Environment]::ProcessorCount)

[pscustomobject]@{
    checked_at  = (Get-Date).ToString('o')
    idle_minutes = [Math]::Round($idleMinutesRaw, 1)
    on_ac       = $onAc
    free_ram_gb = [Math]::Round($freeGbRaw, 2)
    # -1 = no CPU reading: vetro-hil parses a number here, and bench_ok is false then.
    cpu_load_pct = if ($null -eq $cpuLoadRaw) { -1 } else { [int][Math]::Round($cpuLoadRaw) }
    policy      = $policy
} | ConvertTo-Json -Depth 4
