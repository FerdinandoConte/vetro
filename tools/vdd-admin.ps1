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
    2. Folder: C:\VirtualDisplayDriver becomes a new folder that belongs to Administrators, with full access for
       Administrators and SYSTEM and read access for Users and LOCAL SERVICE (the account the driver runs as). Today any
       program of any user can rewrite the settings. The earlier folder is moved inside it, untouched, as "before-vetro";
       only its settings are copied. No owner or ACL of an existing file is ever changed, so a link that another program
       plants there leads nowhere. The Vetro engine never writes here, so it needs no entry of its own.
    3. Modes: adds each -Mode missing from vdd_settings.xml (written atomically) and restarts the virtual display device,
       because the driver reads the file only when its device starts.

  -Undo puts the earlier folder back as it was (and restarts the device if the settings changed).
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
$Earlier  = 'before-vetro'
$Note     = 'vetro-note.txt'
$HwId     = 'Root\MttVDD'
# ADR-0017 (a): the list comes from this script, never from the bundle. Same content as tools/vdd-files.sha256 (-SelfTest checks).
$PinnedFiles = @'
ee3501e3120210e16cf198b57cac55b23f4ad41a58f597199d99c47d6a5f5ac8  MttVDD.cat
b0e39e6ea01171f1dca7b047d09100400f40883ce6a4fe1b37eb80ac095d7828  MttVDD.dll
2cb2bbf71a3174bc37e5e12be245eb8b767b6b3aac0ab2b36da55ccc61f943b9  MttVDD.inf
f2d9d56cb62ab7f406b47b0c351aebe8b22486e7567953d591f69d439e03a535  vdd_settings.xml
'@
$Signer = '^CN=(SignPath Foundation|Microsoft Windows Hardware Compatibility Publisher),'
# The owner can always change the ACL, so it counts too.
$AdminOwner = 'S-1-5-32-544'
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

function Test-Link([string]$Path) { [bool]((Get-Item -LiteralPath $Path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) }

function Get-LockedAcl {
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetSecurityDescriptorSddlForm("O:$AdminOwner$LockedDacl", 'Access, Owner')
    $acl
}

# Made by this script: not a link, the exact ACL, and owned by Administrators (an owner can change the ACL back).
function Test-Locked([string]$Dir) {
    if (Test-Link $Dir) { return $false }
    $acl = [IO.Directory]::GetAccessControl($Dir)
    $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -eq $AdminOwner -and (Get-Rules $acl) -eq (Get-Rules (Get-LockedAcl))
}

# A new folder next to $Dir that is locked from its first moment; nobody can guess its name beforehand.
function New-LockedFolder([string]$Dir) {
    $new = "$Dir-vetro-$([guid]::NewGuid().ToString('N'))"
    [IO.Directory]::CreateDirectory($new, (Get-LockedAcl)) | Out-Null
    if (-not (Test-Locked $new)) { throw "the ACL of $new is not the expected one" }
    $new
}

# Deletes our own folder by the names this script writes, never recursively: it may hold somebody's earlier folder.
function Remove-LockedFolder([string]$Dir) {
    foreach ($name in $Settings, $Note) {
        $f = Join-Path $Dir $name
        if (Test-Path -LiteralPath $f) { [IO.File]::Delete($f) }
    }
    [IO.Directory]::Delete($Dir)
}

# The locked folders next to $Dir in which a run that was killed between two renames left the earlier folder.
function Find-Interrupted([string]$Dir) {
    Get-ChildItem -LiteralPath (Split-Path -Parent $Dir) -Directory -Force -Filter "$(Split-Path -Leaf $Dir)-vetro-*" |
        Where-Object { try { Test-Locked $_.FullName } catch { $false } } | # another program's, with an ACL we cannot read
        Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName $Earlier) } | ForEach-Object { $_.FullName }
}

# What to tell the owner about them; nothing if there are none.
function Get-InterruptedNote([string]$Dir) {
    $left = @(Find-Interrupted $Dir)
    if (-not $left) { return }
    $where = @($left | ForEach-Object { Join-Path $_ $Earlier }) -join ', '
    if (Test-Path -LiteralPath $Dir) { "an earlier run was interrupted, and $Dir was made again since. The folder from before that run is still in $where; this script leaves it there." }
    else { "an earlier run was interrupted: the folder from before it is in $where. -Apply and -Undo first put it back as $Dir." }
}

# Puts that folder back if $Dir is missing. Returns whether it did.
function Repair-Folder([string]$Dir) {
    if (Test-Path -LiteralPath $Dir) { return $false }
    $left = @(Find-Interrupted $Dir)
    if (-not $left) { return $false }
    if ($left.Count -gt 1) { throw "more than one interrupted run: $($left -join ', '). Nothing changed." }
    [IO.Directory]::Move((Join-Path $left[0] $Earlier), $Dir)
    Remove-LockedFolder $left[0]
    $true
}

# Swaps $Dir for a locked folder that holds the settings plus $Wanted, and the earlier folder as it was. Every change is a
# rename of a whole folder, which acts on a link itself and never behind it. On any error the earlier folder is put back.
# Returns whether the settings the driver will read differ from before.
function Protect-Folder([string]$Dir, [string[]]$Wanted) {
    Repair-Folder $Dir | Out-Null
    $had = Test-Path -LiteralPath $Dir
    if ($had -and (Test-Link $Dir)) { throw "refusing: $Dir is a link. Nothing changed." }
    $new = New-LockedFolder $Dir
    $old = Join-Path $new $Earlier
    $moved = $false
    try {
        $text = $null
        if ($had) {
            try { [IO.Directory]::Move($Dir, $old) } catch { throw "cannot move $Dir (a program is using it?): $($_.Exception.InnerException.Message)" }
            $moved = $true
            if (Test-Link $old) { throw "refusing: $Dir is a link" }
            # The earlier folder keeps its ACL, so other programs can still delete it: -Undo must know that it was there.
            Write-Atomic (Join-Path $new $Note) "The folder that was here before is in $Earlier. tools/vdd-admin.ps1 -Undo puts it back."
            $f = Join-Path $old $Settings
            if (Test-Path -LiteralPath $f) {
                if (Test-Link $f) { throw "refusing: $Settings is a link" }
                $text = [IO.File]::ReadAllText($f)
            }
        }
        $result = Add-SettingsModes $(if ($text) { $text } else { $BaseSettings }) $Wanted
        Write-Atomic (Join-Path $new $Settings) $result
        [IO.Directory]::Move($new, $Dir)
    } catch {
        $why = "$($_.Exception.Message)"
        if ($moved) {
            try { [IO.Directory]::Move($old, $Dir) } catch { throw "$why. The earlier folder could not be put back: it is in $old" }
        }
        Remove-LockedFolder $new
        throw "$why. The earlier folder is as it was."
    }
    if (-not (Test-Locked $Dir)) { throw "the ACL of $Dir is not the expected one" }
    $result -cne $text
}

# The opposite. Returns whether the settings the driver will read differ from before.
function Restore-Folder([string]$Dir) {
    if (Repair-Folder $Dir) { return $true }
    if (-not (Test-Path -LiteralPath $Dir) -or -not (Test-Locked $Dir)) { throw "$Dir was not made by this script. Nothing changed." }
    $there = Test-Path -LiteralPath (Join-Path $Dir $Earlier)
    $had = $there -or (Test-Path -LiteralPath (Join-Path $Dir $Note))
    if ($had -and -not $there) { throw "the earlier folder, $Dir\$Earlier, is gone: another program deleted it, so it cannot be put back. Nothing changed: the driver keeps its settings in $Dir." }
    $read = { param($d) $f = Join-Path $d $Settings; if ((Test-Path -LiteralPath $f) -and -not (Test-Link $f)) { [IO.File]::ReadAllText($f) } }
    $now = & $read $Dir
    $away = "$Dir-vetro-$([guid]::NewGuid().ToString('N'))"
    [IO.Directory]::Move($Dir, $away)
    $old = Join-Path $away $Earlier
    $before = $null
    if ($had) {
        $before = & $read $old
        try { [IO.Directory]::Move($old, $Dir) } catch {
            $why = "$($_.Exception.Message)"
            [IO.Directory]::Move($away, $Dir)
            throw "cannot put the earlier folder back: $why. Nothing changed."
        }
    }
    Remove-LockedFolder $away
    $before -cne $now
}

function Invoke-Checked([string]$Exe, [string[]]$Arguments) {
    Write-Host "  > $Exe $($Arguments -join ' ')"
    & $Exe @Arguments | Out-Host
    if ($LASTEXITCODE -eq 3010) { Write-Warning 'done, but Windows must restart to finish it'; return }
    if ($LASTEXITCODE -ne 0) { throw "$Exe failed with exit code $LASTEXITCODE" }
}

# A link in the bundle would let its target change after the check.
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

# A property the device does not have comes back as an object without Data, and strict mode makes reading it an error.
function Get-Data($Property) { if ($Property -and $Property.PSObject.Properties['Data']) { $Property.Data } }

function Get-DeviceProperty($Device, [string]$Key) {
    Get-Data (Get-PnpDeviceProperty -InstanceId $Device.InstanceId -KeyName $Key -ErrorAction SilentlyContinue)
}

function Get-DriverVersion($Device) { Get-DeviceProperty $Device 'DEVPKEY_Device_DriverVersion' }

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

        # Folder: lock and undo, with this account in the place of Administrators, so that no rights are needed.
        $me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $rules = (Get-LockedAcl).GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
        $write = [Security.AccessControl.FileSystemRights]'Write, Delete, DeleteSubdirectoriesAndFiles, ChangePermissions, TakeOwnership'
        $writers = @($rules | Where-Object { $_.FileSystemRights -band $write } | ForEach-Object { $_.IdentityReference.Value } | Sort-Object)
        Ok 'only SYSTEM and Administrators can change the folder' (($writers -join ' ') -eq 'S-1-5-18 S-1-5-32-544')
        $conf = Join-Path $dir 'conf'; $inner = Join-Path $conf $Settings
        if ($admin) {
            # CI runs as administrator: the real owner and ACL, still in the temporary folder.
            Ok 'as administrator: the folder is made with the real ACL' ((Protect-Folder $conf @('2960x1848@60')) -and (Test-Locked $conf))
            Ok 'as administrator: and undone' ((Restore-Folder $conf) -and -not (Test-Path -LiteralPath $conf))
        }
        $script:LockedDacl = "$LockedDacl(A;OICI;FA;;;$me)"
        New-Item -ItemType Directory -Path $conf | Out-Null
        [IO.File]::WriteAllText($inner, $m0)
        Ok 'a normal folder is not locked' (-not (Test-Locked $conf))
        [IO.Directory]::SetAccessControl($conf, (& { $a = New-Object Security.AccessControl.DirectorySecurity; $a.SetSecurityDescriptorSddlForm("O:$me$LockedDacl", 'Access, Owner'); $a }))
        Ok 'nor is one with the right ACL and another owner' (-not (Test-Locked $conf))
        $script:AdminOwner = $me
        Ok 'the owner was the only difference' (Test-Locked $conf)
        Remove-Item -LiteralPath $conf -Recurse -Force
        New-Item -ItemType Directory -Path $conf | Out-Null
        [IO.File]::WriteAllText($inner, $m0)
        Ok 'the sample folder starts unlocked' (-not (Test-Locked $conf))
        $prints = { param($d) (Get-Item -LiteralPath $d -Force).CreationTimeUtc.Ticks; Get-Rules ([IO.Directory]::GetAccessControl($d)) }
        $start = (& $prints $conf) -join '|'

        # A junction planted in the folder, to a folder that stands for System32.
        $victim = Join-Path $dir 'victim'; New-Item -ItemType Directory -Path $victim | Out-Null
        [IO.File]::WriteAllText((Join-Path $victim 'system.dll'), 'x')
        $safe = (& $prints $victim) -join '|'
        New-Item -ItemType Junction -Path (Join-Path $conf 'plant') -Target $victim | Out-Null
        Ok 'locking keeps settings that have the modes' (-not (Protect-Folder $conf @('2960x1848@120')))
        Ok 'the folder is locked' (Test-Locked $conf)
        Ok 'with the same settings' ([IO.File]::ReadAllText($inner) -ceq $m0)
        Ok 'what the junction leads to is untouched' (((& $prints $victim) -join '|') -eq $safe -and (Test-Path -LiteralPath (Join-Path $victim 'system.dll')))
        Ok 'undo reports no change of settings' (-not (Restore-Folder $conf))
        Ok 'undo gives the same folder back, its ACL and the junction included' (((& $prints $conf) -join '|') -eq $start -and (Test-Link (Join-Path $conf 'plant')))
        Ok 'and still leaves the target alone' (((& $prints $victim) -join '|') -eq $safe -and (Test-Path -LiteralPath (Join-Path $victim 'system.dll')))
        Throws 'a second undo is refused' { Restore-Folder $conf } '*not made by this script*'
        [IO.Directory]::Delete((Join-Path $conf 'plant'))

        # Errors half way put the earlier folder back.
        $only = { @(Get-ChildItem -LiteralPath $dir -Directory -Force | ForEach-Object Name | Sort-Object) -join ' ' }
        $held = [IO.File]::Open($inner, 'Open', 'Read', 'None')
        try { Throws 'a folder in use is refused' { Protect-Folder $conf @('2960x1848@120') } '*as it was*' } finally { $held.Dispose() }
        [IO.File]::WriteAllText($inner, 'not xml')
        Throws 'bad settings are refused after the move' { Protect-Folder $conf @('2960x1848@120') } '*as it was*'
        Ok 'and the earlier folder is back, with nothing left over' (((& $prints $conf) -join '|') -eq $start -and (& $only) -eq 'conf victim')
        [IO.File]::WriteAllText($inner, $m0)

        Ok 'a new mode is a change' (Protect-Folder $conf @('2560x1600@90'))
        Ok 'and is in the new file only' ((Get-SettingsModes ([IO.File]::ReadAllText($inner))) -contains '2560x1600@90' -and [IO.File]::ReadAllText((Join-Path $conf "$Earlier\$Settings")) -ceq $m0)
        Ok 'undo takes it out again' ((Restore-Folder $conf) -and [IO.File]::ReadAllText($inner) -ceq $m0)

        # The folder itself is a link; then there is no folder, or no settings file, at all.
        [IO.File]::Delete($inner)
        Ok 'a folder without settings gets a file' (Protect-Folder $conf @('2960x1848@60'))
        Ok 'and undo takes the file away' ((Restore-Folder $conf) -and -not (Test-Path -LiteralPath $inner))
        [IO.Directory]::Delete($conf)
        New-Item -ItemType Directory -Path $conf | Out-Null
        [IO.File]::WriteAllText($inner, $m0)
        Protect-Folder $conf @('2960x1848@60') | Out-Null
        Remove-Item -LiteralPath (Join-Path $conf $Earlier) -Recurse -Force
        Throws 'undo refuses when the earlier folder was deleted' { Restore-Folder $conf } '*is gone*Nothing changed*'
        Ok 'and leaves the driver its settings' ((Test-Locked $conf) -and [IO.File]::ReadAllText($inner) -ceq $m0)
        Remove-LockedFolder $conf
        # Killed between the two renames: the folder is gone, and the earlier one is inside a locked folder.
        $cut = {
            New-Item -ItemType Directory -Path $conf | Out-Null
            [IO.File]::WriteAllText($inner, $m0)
            $half = New-LockedFolder $conf
            [IO.Directory]::Move($conf, (Join-Path $half $Earlier))
        }
        Ok 'without an interrupted run there is nothing to say' ($null -eq (Get-InterruptedNote $conf))
        & $cut
        $left = Join-Path (Find-Interrupted $conf) $Earlier
        Ok 'after a kill half way the note says what will be put back' ((Get-InterruptedNote $conf) -like "*in $left. -Apply and -Undo first*")
        New-Item -ItemType Directory -Path $conf | Out-Null
        Ok 'and where the earlier folder is if the folder was made again' ((Get-InterruptedNote $conf) -like "*made again*still in $left;*")
        Ok 'which is then left alone' (-not (Repair-Folder $conf) -and (Test-Path -LiteralPath $left))
        [IO.Directory]::Delete($conf)
        Ok 'undo after a kill half way puts the earlier folder back' ((Restore-Folder $conf) -and -not (Test-Locked $conf) -and [IO.File]::ReadAllText($inner) -ceq $m0)
        Remove-Item -LiteralPath $conf -Recurse -Force
        & $cut
        Protect-Folder $conf @('2960x1848@60') | Out-Null
        Ok 'so does a new run, before it starts' ((Test-Locked $conf) -and [IO.File]::ReadAllText((Join-Path $conf "$Earlier\$Settings")) -ceq $m0)
        Restore-Folder $conf | Out-Null
        Remove-Item -LiteralPath $conf -Recurse -Force
        $fake = New-Item -ItemType Directory -Path "$conf-vetro-planted\$Earlier"
        Ok 'a folder that another program planted is not one of ours' (-not (Repair-Folder $conf) -and -not (Test-Path -LiteralPath $conf))
        Remove-Item -LiteralPath (Split-Path -Parent $fake.FullName) -Recurse -Force
        Ok 'without a folder one is made' ((Protect-Folder $conf @('2960x1848@60')) -and (Test-Locked $conf))
        Ok 'and undo removes it' ((Restore-Folder $conf) -and -not (Test-Path -LiteralPath $conf))
        New-Item -ItemType Junction -Path $conf -Target $victim | Out-Null
        Throws 'a link in the place of the folder is refused' { Protect-Folder $conf @('2960x1848@60') } '*is a link*'
        Ok 'and never counts as locked' (-not (Test-Locked $conf))
        [IO.Directory]::Delete($conf)
        Ok 'nothing is left over' ((& $only) -eq 'victim' -and ((& $prints $victim) -join '|') -eq $safe)

        Ok 'a device property that does not exist is empty' ($null -eq (Get-Data ([pscustomobject]@{ KeyName = 'x'; Type = 'Empty' })) -and $null -eq (Get-Data $null))
        Ok 'one that exists is read' ((Get-Data ([pscustomobject]@{ Data = '1.2' })) -eq '1.2')
        # Read-only, on whatever devices this PC has.
        foreach ($d in @(Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { -not $_.Service } | Select-Object -First 5)) { Get-DriverVersion $d | Out-Null }
        Ok 'reading the driver version of real devices never fails' $true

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

$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if ($SelfTest) { Invoke-SelfTest; exit 0 }
if ($VerifyBundle) {
    Test-Bundle $VerifyBundle
    Write-Host "Bundle OK: every file is pinned; catalog signed by $(Test-Catalog $VerifyBundle)"
    exit 0
}

$plan = $PSCmdlet.ParameterSetName -eq 'Plan'
if (-not $plan -and -not $admin) { throw 'Run this from an administrator PowerShell. Nothing changed.' }
$file = Join-Path $ConfDir $Settings

if ($RemoveDriver) {
    $devices = Get-Vdd
    if (-not $devices) { Write-Host 'No virtual display device; nothing to remove.'; exit 0 }
    foreach ($d in $devices) {
        $inf = Get-DeviceProperty $d 'DEVPKEY_Device_DriverInfPath'
        Invoke-Checked 'pnputil.exe' @('/remove-device', $d.InstanceId)
        if ($inf -match '^oem\d+\.inf$') { Invoke-Checked 'pnputil.exe' @('/delete-driver', $inf, '/uninstall') }
        else { Write-Warning "no driver package is known for $($d.InstanceId): only the device was removed" }
    }
    Write-Host "Driver removed. $ConfDir is left as it is."
    exit 0
}

$interrupted = Get-InterruptedNote $ConfDir
if ($interrupted) { Write-Warning $interrupted }

if ($Undo) {
    $changed = Restore-Folder $ConfDir
    Write-Host "Folder: the earlier $ConfDir is back$(if (-not (Test-Path -LiteralPath $ConfDir)) { ' (there was none, so it is gone)' })."
    if ($changed) { Write-Host 'Device: restarting it (the screens may flicker).'; Restart-Vdd }
    Write-Host 'Undone. The driver itself stays installed (-RemoveDriver removes it).'
    exit 0
}

# Plan and -Apply share the checks, so the plan shows what -Apply would do.
$wanted = @($Mode | ForEach-Object { $_ -split ',' } | Where-Object { $_ } | ForEach-Object { ConvertTo-Mode $_.Trim() })
$found = Get-Vdd
$devices = @($found | Where-Object { Get-DriverVersion $_ })
$broken = @($found | Where-Object { -not (Get-DriverVersion $_) })
$repaired = -not $plan -and (Repair-Folder $ConfDir)
if ($repaired) { Write-Host "Folder: $ConfDir from before the interrupted run is back." }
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
Write-Host "  2. folder ${ConfDir}: $(if ($locked) { 'already read-only for normal programs' } elseif ($folder) { "replace it with one that is read-only for normal programs; the earlier one moves to $ConfDir\$Earlier, -Undo puts it back" } else { 'create it, read-only for normal programs' })"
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
    if (-not $locked) {
        Write-Host "Folder: a new $ConfDir, owner Administrators, ACL $LockedDacl"
        $write = Protect-Folder $ConfDir $wanted
        if ($folder) { Write-Host "Folder: the earlier one is in $ConfDir\$Earlier, unchanged." }
        Write-Host "Settings: $file has $((Get-SettingsModes ([IO.File]::ReadAllText($file))) -join ', ')"
    } elseif ($write) {
        Write-Host "Settings: writing $file ($((Get-SettingsModes $new) -join ', '))"
        Write-Atomic $file $new
    }

    if (-not $devices) {
        foreach ($d in $broken) { Invoke-Checked 'pnputil.exe' @('/remove-device', $d.InstanceId) }
        Write-Host "Driver: creating the device $HwId and installing the driver (Windows may ask to trust the publisher)."
        if (Install-Driver (Join-Path $pkg 'MttVDD.inf')) { Write-Host 'Windows asks for a restart to finish.' }
    } elseif ($write -or $repaired) { # without its folder the driver may have started with no settings
        Write-Host 'Device: restarting it, so the driver reads the new modes (the screens may flicker).'
        Restart-Vdd
    }
} finally {
    # The compiled helper can stay locked by this process: its folder is then left behind, harmless and admin-only.
    if ($stage) { Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue }
}
Write-Host 'Done. To go back: the same command with -Undo instead of -Apply.'
