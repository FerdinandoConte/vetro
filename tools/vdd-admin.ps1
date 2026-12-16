<#
.SYNOPSIS
  The one-time administrator step for the virtual monitor (ADR-0017, ADR-0021): installs the pinned Virtual Display
  Driver if it is missing, gives it the tablet's modes, and makes its settings folder read-only for normal programs.

.DESCRIPTION
  Without a switch it only prints the state and the plan: nothing changes and no administrator rights are needed.
  The owner runs the switches below from an administrator PowerShell; an agent never does.

  -Apply, only what is missing, printing each change:
    1. Driver (only if no device has hardware id Root\MttVDD): copies the bundle (-Source) to a new folder under
       Program Files, which only administrators can write, and checks it THERE: every file against the SHA-256 list inside
       this script, and the signature and signer of MttVDD.cat. Then creates the device and installs the driver on it.
       An installed driver of another version is reported and left as it is. A device without a driver (an install that
       failed half way) is removed first and counts as missing.
    2. Folder: C:\VirtualDisplayDriver gets an ACL with full access for Administrators and SYSTEM and read access for
       Users and LOCAL SERVICE (the account the driver runs as). Today any program of any user can rewrite the settings.
       The Vetro engine never writes there, so it needs no entry of its own.
    3. Modes: adds each -Mode missing from vdd_settings.xml (written atomically) and restarts the virtual display device,
       because the driver reads the file only when its device starts.
  The folder's earlier ACL, owners and settings are kept in C:\VirtualDisplayDriver\vetro-backup.json.

  -Undo puts the ACL, the owners and those settings back (and restarts the device if the settings changed).
  -RemoveDriver removes the virtual display device and its driver package.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\vdd-admin.ps1
.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\vdd-admin.ps1 -Apply
.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\vdd-admin.ps1 -Apply -Mode 2560x1600@120
.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\vdd-admin.ps1 -Undo
#>
[CmdletBinding(DefaultParameterSetName = 'Plan')]
param(
    [Parameter(ParameterSetName = 'Apply', Mandatory = $true)][switch]$Apply,
    [Parameter(ParameterSetName = 'Undo', Mandatory = $true)][switch]$Undo,
    [Parameter(ParameterSetName = 'Remove', Mandatory = $true)][switch]$RemoveDriver,
    # Checks this script's logic in temporary folders; no administrator rights, no change to the PC.
    [Parameter(ParameterSetName = 'SelfTest', Mandatory = $true)][switch]$SelfTest,
    # Checks a bundle (hash list, catalog signature) and nothing else; CI runs it on the bundle the installer ships.
    [Parameter(ParameterSetName = 'Verify', Mandatory = $true)][string]$VerifyBundle,
    [Parameter(ParameterSetName = 'Plan')][Parameter(ParameterSetName = 'Apply')]
    [string[]]$Mode = @('2960x1848@60', '2960x1848@120'),
    # The bundle: tools\fetch-vdd.ps1 puts it here; the installer puts it in %LOCALAPPDATA%\Vetro\vdd.
    [Parameter(ParameterSetName = 'Plan')][Parameter(ParameterSetName = 'Apply')]
    [string]$Source
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2
# Not a param default: with -File, Windows PowerShell 5.1 has no $PSScriptRoot there yet.
if (-not $Source) { $Source = Join-Path (Split-Path -Parent $PSScriptRoot) 'third_party\vdd' }

$ConfDir  = 'C:\VirtualDisplayDriver'
$Settings = 'vdd_settings.xml'
$Backup   = 'vetro-backup.json'
$HwId     = 'Root\MttVDD'
# ADR-0017 (a): the list comes from this script, never from the bundle. Same content as tools/vdd-files.sha256 (-SelfTest checks).
$PinnedFiles = @'
ee3501e3120210e16cf198b57cac55b23f4ad41a58f597199d99c47d6a5f5ac8  MttVDD.cat
b0e39e6ea01171f1dca7b047d09100400f40883ce6a4fe1b37eb80ac095d7828  MttVDD.dll
2cb2bbf71a3174bc37e5e12be245eb8b767b6b3aac0ab2b36da55ccc61f943b9  MttVDD.inf
f2d9d56cb62ab7f406b47b0c351aebe8b22486e7567953d591f69d439e03a535  vdd_settings.xml
'@
$Signer = '^CN=(SignPath Foundation|Microsoft Windows Hardware Compatibility Publisher),'
# Administrators and SYSTEM full; Users and LOCAL SERVICE read and execute; nothing inherited from C:\.
$LockedDacl = 'D:PAI(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)(A;OICI;0x1200a9;;;LS)'
# The driver shows no monitor at all somewhere above 96 modes (upstream issue 254).
$MaxModes = 96

# ---- settings file ----

function ConvertTo-Mode([string]$Text) {
    if ($Text -notmatch '^(\d{3,5})x(\d{3,5})@(\d{2,3})$') { throw "'$Text' is not a mode like 2960x1848@120." }
    '{0}x{1}@{2}' -f [int]$Matches[1], [int]$Matches[2], [int]$Matches[3]
}

function Read-SettingsXml([string]$Text) {
    if ($Text.Length -gt 1MB) { throw 'the settings file is larger than 1 MB' }
    $opt = New-Object System.Xml.XmlReaderSettings
    $opt.DtdProcessing = 'Prohibit'
    $opt.XmlResolver = $null
    $doc = New-Object System.Xml.XmlDocument
    $doc.XmlResolver = $null
    $doc.PreserveWhitespace = $true
    $reader = [System.Xml.XmlReader]::Create((New-Object IO.StringReader ($Text.TrimStart([char]0xFEFF))), $opt)
    try { $doc.Load($reader) } finally { $reader.Dispose() }
    if ($doc.DocumentElement.Name -ne 'vdd_settings') { throw "the settings file's root is <$($doc.DocumentElement.Name)>, not <vdd_settings>" }
    $doc
}

# The modes the driver builds from the file (its loadSettings): each resolution at its own rate and at every global rate.
function Get-SettingsModes([string]$Text) {
    $doc = Read-SettingsXml $Text
    $num = { param($node, $what)
        if (-not $node -or $node.InnerText.Trim() -notmatch '^\d{1,5}(\.\d+)?$') { throw "the settings file has a bad $what" }
        [int][Math]::Round([double]::Parse($node.InnerText.Trim(), [Globalization.CultureInfo]::InvariantCulture)) }
    $global = @($doc.SelectNodes('//g_refresh_rate') | ForEach-Object { & $num $_ 'g_refresh_rate' })
    $modes = foreach ($r in $doc.SelectNodes('//resolution')) {
        $w = & $num $r.SelectSingleNode('width') 'width'; $h = & $num $r.SelectSingleNode('height') 'height'
        foreach ($hz in @(& $num $r.SelectSingleNode('refresh_rate') 'refresh_rate') + $global) { "${w}x${h}@${hz}" }
    }
    @($modes | Select-Object -Unique)
}

function Add-SettingsModes([string]$Text, [string[]]$Wanted) {
    $have = Get-SettingsModes $Text
    $missing = @($Wanted | Where-Object { $_ -notin $have } | Select-Object -Unique)
    if (-not $missing) { return $Text }
    $doc = Read-SettingsXml $Text
    $list = $doc.SelectSingleNode('/vdd_settings/resolutions')
    if (-not $list) { $list = $doc.DocumentElement.AppendChild($doc.CreateElement('resolutions')) }
    foreach ($m in $missing) {
        $v = $m -split '[x@]'
        $res = $list.AppendChild($doc.CreateElement('resolution'))
        foreach ($f in @('width', $v[0]), @('height', $v[1]), @('refresh_rate', $v[2])) {
            $res.AppendChild($doc.CreateElement($f[0])).InnerText = $f[1]
        }
    }
    $new = $doc.OuterXml
    $n = @(Get-SettingsModes $new).Count
    if ($n -gt $MaxModes) { throw "the settings would hold $n modes; above $MaxModes the driver shows no monitor" }
    $new
}

# What a fresh install starts from: one monitor, 8-bit SDR, no logging, hardware cursor (capture needs the cursor apart).
$BaseSettings = @'
<?xml version='1.0' encoding='utf-8'?>
<vdd_settings>
    <monitors><count>1</count></monitors>
    <gpu><friendlyname>default</friendlyname></gpu>
    <global></global>
    <resolutions></resolutions>
    <logging><SendLogsThroughPipe>false</SendLogsThroughPipe><logging>false</logging><debuglogging>false</debuglogging></logging>
    <colour><SDR10bit>false</SDR10bit><HDRPlus>false</HDRPlus><ColourFormat>RGB</ColourFormat></colour>
    <cursor><HardwareCursor>true</HardwareCursor><CursorMaxX>128</CursorMaxX><CursorMaxY>128</CursorMaxY><AlphaCursorSupport>true</AlphaCursorSupport><XorCursorSupportLevel>2</XorCursorSupportLevel></cursor>
    <edid><CustomEdid>false</CustomEdid><PreventSpoof>false</PreventSpoof><EdidCeaOverride>false</EdidCeaOverride></edid>
</vdd_settings>
'@

# The whole new file or the old one, never half: temporary file in the same folder, flushed to disk, then swapped in.
function Write-Atomic([string]$Path, [string]$Text) {
    $tmp = "$Path.$([guid]::NewGuid().ToString('N')).tmp"
    try {
        $bytes = (New-Object Text.UTF8Encoding $false).GetBytes($Text)
        $f = [IO.File]::Open($tmp, 'CreateNew', 'Write', 'None')
        try { $f.Write($bytes, 0, $bytes.Length); $f.Flush($true) } finally { $f.Dispose() }
        if (Test-Path -LiteralPath $Path) { [IO.File]::Replace($tmp, $Path, [NullString]::Value) } else { [IO.File]::Move($tmp, $Path) }
    } finally { if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Force } }
}

# ---- folder ACL ----

function Get-Rules($Acl) {
    $rules = $Acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]) |
        ForEach-Object { '{0} {1} {2} {3} {4}' -f $_.IdentityReference.Value, [int]$_.FileSystemRights, $_.InheritanceFlags, $_.PropagationFlags, $_.AccessControlType }
    ((@($rules) | Sort-Object) -join "`n") + "`nprotected=" + $Acl.AreAccessRulesProtected
}

function Test-Locked([string]$Dir) {
    $want = New-Object Security.AccessControl.DirectorySecurity
    $want.SetSecurityDescriptorSddlForm($LockedDacl, 'Access')
    (Get-Rules ([IO.Directory]::GetAccessControl($Dir))) -eq (Get-Rules $want)
}

function Set-Dacl([string]$Dir, [string]$Sddl) {
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetSecurityDescriptorSddlForm($Sddl, 'Access')
    [IO.Directory]::SetAccessControl($Dir, $acl)
}

function Invoke-Checked([string]$Exe, [string[]]$Arguments) {
    Write-Host "  > $Exe $($Arguments -join ' ')"
    & $Exe @Arguments | Out-Host
    if ($LASTEXITCODE -eq 3010) { Write-Warning 'done, but Windows must restart to finish it'; return }
    if ($LASTEXITCODE -ne 0) { throw "$Exe failed with exit code $LASTEXITCODE" }
}

function Get-Owners([string]$Dir) {
    foreach ($i in @(Get-Item -LiteralPath $Dir -Force) + @(Get-ChildItem -LiteralPath $Dir -Recurse -Force)) {
        @{ path = $i.FullName; owner = (Get-Acl -LiteralPath $i.FullName).GetOwner([Security.Principal.SecurityIdentifier]).Value }
    }
}

# Owners and ACL from the backup file. The ACL comes last but one and the backup goes last: until the ACL is back the folder
# is still locked, so after a failure -Undo can run again.
function Restore-Folder([string]$Dir, [string]$BackupFile) {
    $b = [IO.File]::ReadAllText($BackupFile) | ConvertFrom-Json
    foreach ($o in $b.owners) {
        if (Test-Path -LiteralPath $o.path) { Invoke-Checked 'icacls.exe' @($o.path, '/setowner', "*$($o.owner)", '/L', '/Q') }
    }
    Write-Host "ACL: putting the earlier one back on ${Dir}: $($b.dacl)"
    Set-Dacl $Dir $b.dacl
    Remove-Item -LiteralPath $BackupFile -Force
}

# A link planted in the folder would redirect what an administrator writes.
function Assert-NoLinks([string]$Dir) {
    $items = @(Get-Item -LiteralPath $Dir -Force) + @(Get-ChildItem -LiteralPath $Dir -Recurse -Force)
    $links = @($items | Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint })
    if ($links) { throw "refusing: $($links[0].FullName) is a link" }
}

# ---- driver ----

function Test-Bundle([string]$Dir) {
    $want = @{}
    foreach ($line in ($PinnedFiles -split "`r?`n" | Where-Object { $_ })) { $sha, $name = $line -split '  ', 2; $want[$name] = $sha }
    $files = @(Get-ChildItem -LiteralPath $Dir -Recurse -File -Force | Where-Object { $_.Name -ne 'SHA256SUMS.txt' })
    if ($files.Count -ne $want.Count) { throw "the bundle has $($files.Count) files, expected $($want.Count)" }
    foreach ($f in $files) {
        $rel = $f.FullName.Substring((Get-Item -LiteralPath $Dir).FullName.TrimEnd('\').Length + 1)
        $sha = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        if (-not $want.ContainsKey($rel) -or $want[$rel] -ne $sha) { throw "$rel is not the pinned file (SHA-256 $sha)" }
    }
}

function Test-Catalog([string]$Dir) {
    $sig = Get-AuthenticodeSignature -LiteralPath (Join-Path $Dir 'MttVDD.cat')
    if ($sig.Status -ne 'Valid') { throw "the driver catalog's signature is $($sig.Status)" }
    if ($sig.SignerCertificate.Subject -notmatch $Signer) { throw "unexpected catalog signer: $($sig.SignerCertificate.Subject)" }
    $sig.SignerCertificate.Subject
}

# Every class: a device whose driver install failed may have none.
function Get-Vdd { @(Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.HardwareID -contains $HwId }) }

function Get-DriverVersion($Device) {
    (Get-PnpDeviceProperty -InstanceId $Device.InstanceId -KeyName 'DEVPKEY_Device_DriverVersion' -ErrorAction SilentlyContinue).Data
}

# The steps of `devcon install <inf> <hwid>`: create a root-enumerated device, then install the driver on it. If that fails
# the device is removed again.
function Install-Driver([string]$Inf) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class VddSetup {
    [StructLayout(LayoutKind.Sequential)]
    struct SP_DEVINFO_DATA { public uint cbSize; public Guid ClassGuid; public uint DevInst; public IntPtr Reserved; }
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SetupDiGetINFClass(string inf, out Guid g, StringBuilder cls, uint size, IntPtr req);
    [DllImport("setupapi.dll", SetLastError = true)]
    static extern IntPtr SetupDiCreateDeviceInfoList(ref Guid g, IntPtr hwnd);
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SetupDiCreateDeviceInfo(IntPtr set, string name, ref Guid g, string desc, IntPtr hwnd, uint flags, ref SP_DEVINFO_DATA d);
    [DllImport("setupapi.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool SetupDiSetDeviceRegistryProperty(IntPtr set, ref SP_DEVINFO_DATA d, uint prop, byte[] buf, uint size);
    [DllImport("setupapi.dll", SetLastError = true)]
    static extern bool SetupDiCallClassInstaller(uint dif, IntPtr set, ref SP_DEVINFO_DATA d);
    [DllImport("setupapi.dll", SetLastError = true)]
    static extern bool SetupDiDestroyDeviceInfoList(IntPtr set);
    [DllImport("newdev.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool UpdateDriverForPlugAndPlayDevices(IntPtr hwnd, string hwid, string inf, uint flags, out bool reboot);
    static void Check(bool ok, string what) {
        if (!ok) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error(), what);
    }
    public static bool Install(string inf, string hwid) {
        Guid g; var cls = new StringBuilder(64);
        Check(SetupDiGetINFClass(inf, out g, cls, 64, IntPtr.Zero), "SetupDiGetINFClass");
        IntPtr set = SetupDiCreateDeviceInfoList(ref g, IntPtr.Zero);
        if (set == new IntPtr(-1)) Check(false, "SetupDiCreateDeviceInfoList");
        try {
            var d = new SP_DEVINFO_DATA(); d.cbSize = (uint)Marshal.SizeOf(typeof(SP_DEVINFO_DATA));
            Check(SetupDiCreateDeviceInfo(set, cls.ToString(), ref g, null, IntPtr.Zero, 1 /*DICD_GENERATE_ID*/, ref d), "SetupDiCreateDeviceInfo");
            byte[] ids = Encoding.Unicode.GetBytes(hwid + "\0\0"); // REG_MULTI_SZ
            Check(SetupDiSetDeviceRegistryProperty(set, ref d, 1 /*SPDRP_HARDWAREID*/, ids, (uint)ids.Length), "SetupDiSetDeviceRegistryProperty");
            Check(SetupDiCallClassInstaller(0x19 /*DIF_REGISTERDEVICE*/, set, ref d), "DIF_REGISTERDEVICE");
            bool reboot;
            if (!UpdateDriverForPlugAndPlayDevices(IntPtr.Zero, hwid, inf, 1 /*INSTALLFLAG_FORCE*/, out reboot)) {
                var why = new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
                bool removed = SetupDiCallClassInstaller(0x05 /*DIF_REMOVE*/, set, ref d);
                throw new Exception("the driver was not installed: " + why.Message + (removed
                    ? " (the new device was removed again)" : " (and the new device could not be removed; -Apply removes it next time)"));
            }
            return reboot;
        } finally { SetupDiDestroyDeviceInfoList(set); }
    }
}
'@
    [VddSetup]::Install($Inf, $HwId)
}

function Restart-Vdd {
    foreach ($d in Get-Vdd) { Invoke-Checked 'pnputil.exe' @('/restart-device', $d.InstanceId) }
}

# ---- self test ----

function Invoke-SelfTest {
    $script:n = 0
    function Ok($What, $Cond) { if (-not $Cond) { throw "SelfTest FAILED: $What" }; Write-Host "ok   $What"; $script:n++ }
    function Throws($What, [scriptblock]$Do, $Like) {
        $msg = ''
        try { & $Do | Out-Null } catch { $msg = "$_" }
        Ok $What ($msg -and $msg -like $Like)
    }
    $dir = Join-Path ([IO.Path]::GetTempPath()) ('vdd-admin-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $dir | Out-Null
    try {
        $repo = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'vdd-files.sha256'))
        Ok 'the pinned list is tools/vdd-files.sha256' (($repo -replace '\s+', ' ').Trim() -eq ($PinnedFiles -replace '\s+', ' ').Trim())

        # Settings: reading, as the driver does.
        $two = Add-SettingsModes $BaseSettings @('2960x1848@60', '2960x1848@120')
        Ok 'modes added to the base settings read back' (((Get-SettingsModes $two) -join ' ') -eq '2960x1848@60 2960x1848@120')
        $m0 = $BaseSettings -replace '<global></global>', '<global><g_refresh_rate>60</g_refresh_rate><g_refresh_rate>120</g_refresh_rate></global>' `
            -replace '<resolutions></resolutions>', '<resolutions><resolution><width>2960</width><height>1848</height><refresh_rate>120</refresh_rate></resolution></resolutions>'
        Ok 'global rates apply to every resolution' (((Get-SettingsModes $m0) -join ' ') -eq '2960x1848@120 2960x1848@60')
        Ok 'settings that have the modes stay byte for byte' ((Add-SettingsModes $m0 @('2960x1848@60')) -ceq $m0)
        $more = Add-SettingsModes $m0 @('2560x1600@90')
        Ok 'a new mode keeps the rest' ((Get-SettingsModes $more) -contains '2560x1600@90' -and (Get-SettingsModes $more) -contains '2960x1848@120' -and $more.Contains('<HardwareCursor>true</HardwareCursor>'))
        Ok 'a byte order mark is accepted' ((Get-SettingsModes ([char]0xFEFF + $m0)).Count -eq 2)
        Throws 'broken XML is refused' { Get-SettingsModes '<vdd_settings><resolutions>' } '*'
        Throws 'a DTD is refused' { Get-SettingsModes '<!DOCTYPE a [<!ENTITY x "y">]><vdd_settings/>' } '*DTD*'
        Throws 'another root is refused' { Get-SettingsModes '<other/>' } '*vdd_settings*'
        Throws 'a bad number is refused' { Get-SettingsModes ($m0 -replace '>2960<', '>-1<') } '*bad width*'
        Throws 'a missing number is refused' { Get-SettingsModes ($m0 -replace '<height>1848</height>', '') } '*bad height*'
        Throws 'an oversized file is refused' { Get-SettingsModes ('x' * (1MB + 1)) } '*1 MB*'
        Throws 'too many modes are refused' { Add-SettingsModes $BaseSettings @(1..97 | ForEach-Object { "$(1000 + $_)x1000@60" }) } '*97 modes*'
        Ok 'a mode argument is normalised' ((ConvertTo-Mode '2960x1848@060') -eq '2960x1848@60')
        foreach ($bad in '2960x1848', '2960x1848@120hz', '1x1@60', '2960x1848@120; calc', '') { Throws "mode '$bad' is refused" { ConvertTo-Mode $bad } '*not a mode*' }

        # Settings: writing.
        $file = Join-Path $dir $Settings
        Write-Atomic $file 'one'; Write-Atomic $file $two
        Ok 'an atomic write creates and replaces, and leaves no temporary file' ([IO.File]::ReadAllText($file) -ceq $two -and @(Get-ChildItem $dir).Count -eq 1)
        $held = [IO.File]::Open($file, 'Open', 'Read', 'None')
        try { Throws 'a write that cannot finish fails' { Write-Atomic $file 'three' } '*' } finally { $held.Dispose() }
        Ok 'and leaves the old file whole' ([IO.File]::ReadAllText($file) -ceq $two -and @(Get-ChildItem $dir).Count -eq 1)

        # ACL: lock and undo, on this folder.
        $before = [IO.Directory]::GetAccessControl($dir)
        Ok 'a normal folder is not locked' (-not (Test-Locked $dir))
        Set-Dacl $dir $LockedDacl
        try {
            Ok 'the locked ACL is recognised' (Test-Locked $dir)
            $rules = [IO.Directory]::GetAccessControl($dir).GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
            $write = [Security.AccessControl.FileSystemRights]'Write, Delete, DeleteSubdirectoriesAndFiles, ChangePermissions, TakeOwnership'
            $writers = @($rules | Where-Object { $_.FileSystemRights -band $write } | ForEach-Object { $_.IdentityReference.Value } | Sort-Object)
            Ok 'only SYSTEM and Administrators can change it' (($writers -join ' ') -eq 'S-1-5-18 S-1-5-32-544')
        } finally { Set-Dacl $dir $before.GetSecurityDescriptorSddlForm('Access') }
        Ok 'undo gives the same ACL back' ((Get-Rules ([IO.Directory]::GetAccessControl($dir))) -eq (Get-Rules $before))

        # The folder part of -Undo. The owner is the account running this, which needs no administrator rights.
        $bak = Join-Path $dir $Backup
        $sddl = $before.GetSecurityDescriptorSddlForm('Access')
        Write-Atomic $bak (@{ dacl = 'not an ACL'; owners = @(Get-Owners $dir); settings = $two } | ConvertTo-Json -Depth 4)
        Throws 'a failed undo is reported' { Restore-Folder $dir $bak } '*'
        Ok 'and keeps its backup' (Test-Path -LiteralPath $bak)
        $owners = @(Get-Owners $dir)
        Ok 'the folder and its files have an owner in the backup' ($owners.Count -eq 3 -and -not @($owners | Where-Object { $_.owner -notlike 'S-1-*' }))
        Write-Atomic $bak (@{ dacl = $sddl; owners = $owners; settings = $two } | ConvertTo-Json -Depth 4)
        Restore-Folder $dir $bak
        Ok 'a good undo restores the ACL and then deletes the backup' ((Get-Rules ([IO.Directory]::GetAccessControl($dir))) -eq (Get-Rules $before) -and -not (Test-Path -LiteralPath $bak))

        Invoke-Checked 'cmd.exe' @('/c', 'exit 3010') 3>$null
        Ok 'exit code 3010 (restart needed) is not a failure' $true
        Throws 'another exit code is' { Invoke-Checked 'cmd.exe' @('/c', 'exit 5') } '*exit code 5*'

        # Bundle: a wrong file, a missing file and an unsigned catalog.
        $b = Join-Path $dir 'bundle'; New-Item -ItemType Directory -Path $b | Out-Null
        Throws 'an incomplete bundle is refused' { Test-Bundle $b } '*0 files*'
        foreach ($f in 'MttVDD.cat', 'MttVDD.dll', 'MttVDD.inf', 'vdd_settings.xml') { [IO.File]::WriteAllText((Join-Path $b $f), 'x') }
        Throws 'a changed file is refused' { Test-Bundle $b } '*not the pinned file*'
        Throws 'an unsigned catalog is refused' { Test-Catalog $b } '*signature is*'
    } finally { Remove-Item -LiteralPath $dir -Recurse -Force }
    Write-Host "SelfTest passed ($script:n cases)."
}

# ---- main ----

if ($SelfTest) { Invoke-SelfTest; exit 0 }
if ($VerifyBundle) {
    Test-Bundle $VerifyBundle
    Write-Host "Bundle OK: every file is pinned; catalog signed by $(Test-Catalog $VerifyBundle)"
    exit 0
}

$plan = $PSCmdlet.ParameterSetName -eq 'Plan'
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $plan -and -not $admin) { throw 'Run this from an administrator PowerShell. Nothing changed.' }
$file = Join-Path $ConfDir $Settings
$saved = Join-Path $ConfDir $Backup

if ($RemoveDriver) {
    $devices = Get-Vdd
    if (-not $devices) { Write-Host 'No virtual display device; nothing to remove.'; exit 0 }
    foreach ($d in $devices) {
        $inf = (Get-PnpDeviceProperty -InstanceId $d.InstanceId -KeyName 'DEVPKEY_Device_DriverInfPath').Data
        Invoke-Checked 'pnputil.exe' @('/remove-device', $d.InstanceId)
        if ($inf -match '^oem\d+\.inf$') { Invoke-Checked 'pnputil.exe' @('/delete-driver', $inf, '/uninstall') }
    }
    Write-Host "Driver removed. $ConfDir is left as it is."
    exit 0
}

if ($Undo) {
    # Only a backup from a locked folder: anyone could have written one into an open folder.
    if (-not (Test-Path -LiteralPath $saved) -or -not (Test-Locked $ConfDir)) { throw "no backup of this script in $ConfDir. Nothing changed." }
    $b = [IO.File]::ReadAllText($saved) | ConvertFrom-Json
    $changed = $b.settings -and ([IO.File]::ReadAllText($file) -cne $b.settings)
    if ($changed) { Write-Host "Settings: putting the earlier $file back."; Write-Atomic $file $b.settings }
    Restore-Folder $ConfDir $saved
    if ($changed) { Write-Host 'Device: restarting it (the screens may flicker).'; Restart-Vdd }
    Write-Host 'Undone. The driver itself stays installed (-RemoveDriver removes it).'
    exit 0
}

# Plan and -Apply share the checks, so the plan shows what -Apply would do.
$wanted = @($Mode | ForEach-Object { $_ -split ',' } | Where-Object { $_ } | ForEach-Object { ConvertTo-Mode $_.Trim() })
$found = Get-Vdd
$devices = @($found | Where-Object { Get-DriverVersion $_ })
$broken = @($found | Where-Object { -not (Get-DriverVersion $_) })
$folder = Test-Path -LiteralPath $ConfDir
$locked = $folder -and (Test-Locked $ConfDir)
$text = if ($folder -and (Test-Path -LiteralPath $file)) { [IO.File]::ReadAllText($file) } else { $null }
$new = Add-SettingsModes $(if ($text) { $text } else { $BaseSettings }) $wanted
$write = $new -cne $text

Write-Host $(if ($plan) { 'PLAN (nothing is changed; -Apply does it):' } else { 'APPLYING:' })
if ($devices) {
    $version = Get-DriverVersion $devices[0]
    $dll = Join-Path $env:SystemRoot 'System32\drivers\UMDF\MttVDD.dll'
    $pinned = (Test-Path -LiteralPath $dll) -and $PinnedFiles.Contains((Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash.ToLowerInvariant())
    Write-Host "  1. driver: installed ($($devices[0].InstanceId), version $version, $(if ($pinned) { 'the pinned release' } else { 'NOT the release pinned in this repository' })); left as it is"
} else { Write-Host "  1. driver: missing; install the pinned release from $Source$(if ($broken) { ' (after removing a device left without a driver)' })" }
Write-Host "  2. folder ${ConfDir}: $(if ($locked) { 'already read-only for normal programs' } elseif ($folder) { 'make it read-only for normal programs' } else { 'create it, read-only for normal programs' })"
Write-Host "  3. modes: $(if ($write) { "write $file with $($wanted -join ', ')$(if ($devices) { ' and restart the virtual display device' })" } else { "$($wanted -join ', ') already there; file unchanged" })"
if ($plan) { exit 0 }

$stage = $null
try {
    if (-not $devices) {
        # ADR-0017 (c): checked and installed from a copy that only administrators can change.
        $stage = Join-Path $env:ProgramFiles ('Vetro-vdd-' + [guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $stage | Out-Null
        $pkg = Join-Path $stage 'pkg'
        Copy-Item -LiteralPath $Source -Destination $pkg -Recurse
        Assert-NoLinks $pkg
        Test-Bundle $pkg
        Write-Host "Driver files checked in $pkg; catalog signed by $(Test-Catalog $pkg)"
        # Add-Type compiles in TEMP, which the user's other programs can write.
        $env:TEMP = $stage; $env:TMP = $stage
    }

    # The folder before the driver: a new driver reads its settings as soon as it starts.
    if (-not $folder) { New-Item -ItemType Directory -Path $ConfDir | Out-Null }
    if (-not $locked) {
        Assert-NoLinks $ConfDir
        $old = [IO.Directory]::GetAccessControl($ConfDir).GetSecurityDescriptorSddlForm('Access')
        $owners = @(Get-Owners $ConfDir)
        Write-Host "ACL of ${ConfDir}: was $old; owner $($owners[0].owner)"
        Write-Host "ACL of ${ConfDir}: now $LockedDacl, owner Administrators"
        # The owner first: an owner can always change the ACL back.
        Invoke-Checked 'icacls.exe' @($ConfDir, '/setowner', '*S-1-5-32-544', '/T', '/L', '/Q')
        Set-Dacl $ConfDir $LockedDacl
        if (@(Get-ChildItem -LiteralPath $ConfDir -Force).Count) { Invoke-Checked 'icacls.exe' @("$ConfDir\*", '/reset', '/T', '/L', '/Q') }
        if (-not (Test-Locked $ConfDir)) { throw "the ACL of $ConfDir is not the expected one" }
        # Again, now that nobody else can write: what is in the folder is what stays.
        Assert-NoLinks $ConfDir
        $text = if (Test-Path -LiteralPath $file) { [IO.File]::ReadAllText($file) } else { $null }
        $new = Add-SettingsModes $(if ($text) { $text } else { $BaseSettings }) $wanted
        $write = $new -cne $text
        Write-Atomic $saved (@{ dacl = $old; owners = $owners; settings = $text } | ConvertTo-Json -Depth 4)
        $extra = @(Get-ChildItem -LiteralPath $ConfDir -Force | Where-Object { $_.Name -notin $Settings, $Backup })
        if ($extra) { Write-Warning "other files in ${ConfDir}, not written by Vetro: $($extra.Name -join ', ')" }
    }
    if ($write) { Write-Host "Settings: writing $file ($((Get-SettingsModes $new) -join ', '))"; Write-Atomic $file $new }

    if (-not $devices) {
        foreach ($d in $broken) { Invoke-Checked 'pnputil.exe' @('/remove-device', $d.InstanceId) }
        Write-Host "Driver: creating the device $HwId and installing the driver (Windows may ask to trust the publisher)."
        if (Install-Driver (Join-Path $pkg 'MttVDD.inf')) { Write-Host 'Windows asks for a restart to finish.' }
    } elseif ($write) {
        Write-Host 'Device: restarting it, so the driver reads the new modes (the screens may flicker).'
        Restart-Vdd
    }
} finally {
    # The compiled helper can stay locked by this process: its folder is then left behind, harmless and admin-only.
    if ($stage) { Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue }
}
Write-Host 'Done. To go back: the same command with -Undo instead of -Apply.'
