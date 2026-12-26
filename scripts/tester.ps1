# Help us test (TEST-FOR-US.cmd). For players, not for programmers. ASCII only; PowerShell 5.1 and 7.
#
# It looks at the PC (card, memory, processor, monitor), offers the one or two tests of scripts\tester-tests.psd1 that
# help most there, and for each makes two starts of the game: one with the test's switches, one without, in a random
# order the player is not told. After each start it asks three short questions. In the end it makes one zip with the
# logs, the answers and the PC's data, and says where it lies. It never sends anything.
#
# What it touches:
#   - The switches go to the game as variables of this window only. victory-settings.txt is moved aside for the time
#     of a start, a copy without the test's switches takes its place, and afterwards the file itself is moved back.
#     A window closed in between: the next start of this script puts it back before anything else.
#     The game's own settings.ini (the F1 menu writes there too) is copied before and put back if it changed.
#   - Everything it writes is in this folder: tester-results\ and the zip. One test needs an empty shader folder,
#     which the program refuses below this folder: it is made in the folder of the game's files and deleted after.
#   - The game is started by scripts\play-gta6-framegen.ps1, as by PLAY_FRAMEGEN.cmd (it copies the saves first).
#   - Logs, answers and the PC's data go through scripts\report.ps1's Protect-Text, line by line: no names, no paths.
#
# -Hook <folder>: only for scripts\tests\tester.ps1. pc.json there is the made-up PC, play.ps1 stands in for the game's
# start, full.txt says how many writes fail as on a full drive, noreport.txt leaves the report out.
param([string]$Hook = $env:XIAOHU_TESTER_HOOK)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$inv = [Globalization.CultureInfo]::InvariantCulture
$utf8 = New-Object Text.UTF8Encoding($false)
$work = Join-Path $repo 'tester-results'
$stateFile = Join-Path $work 'state.json'
$doneFile = Join-Path $work 'done.txt'
$settingsFile = Join-Path $repo 'victory-settings.txt'
# The player's own file while a start runs; the mark that there was none; the copy the game got.
$keptFile = Join-Path $work 'your-settings.txt'
$noneFile = Join-Path $work 'you-had-no-settings-file.txt'
$copyFile = Join-Path $work 'settings-of-the-test.txt'
# The game's own settings, %LOCALAPPDATA%\victory\data\<title>\settings.ini, and a copy of them while a start runs.
$gameHome = if ($env:XIAOHU_HOME) { $env:XIAOHU_HOME } elseif ($env:VICTORY_HOME) { $env:VICTORY_HOME } else { "$($env:LOCALAPPDATA)\victory" }
$gameIni = "$gameHome\data\7952987A\settings.ini"
$keptIni = Join-Path $work 'your-settings.ini'
$freshName = 'xiaohu-test-shaders-'
$usualSteps = @(
    'Load your save. Take the same save both times.'
    'Stand still for one minute. Touch nothing.'
    'Turn around slowly for one minute.'
    'Walk or drive through the city for three minutes. Take the same way both times.'
    'Quit the game from its own menu.'
)
$usualRisk = 'The game could freeze or close, or the screen could go black for some seconds.'

try { . (Join-Path $PSScriptRoot 'launch-checks.ps1') } catch { }
# REPORT's own way of leaving out private things. Its script ends with a report, so only the two functions are taken.
$script:privacyOk = $false
$script:leaveSettings = $false
$script:stateWarned = $false
$script:afterResume = ''
$script:lastTail = @()
$script:lock = $null
try {
    $tokens = $null; $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $PSScriptRoot 'report.ps1'), [ref]$tokens, [ref]$errors)
    $wanted = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -in 'New-PrivacyContext', 'Protect-Text' }, $true))
    foreach ($fn in $wanted) { . ([scriptblock]::Create($fn.Extent.Text)) }
    $script:privacyOk = -not $errors -and $wanted.Count -eq 2 -and $wanted.Name -contains 'New-PrivacyContext' -and $wanted.Name -contains 'Protect-Text'
} catch { }

# ---- Talking to the player --------------------------------------------------------------------------------------

function Say([string]$Text = '', [string]$Color = '') {
    $lead = if ($Text -match '^(\s*(?:\d+\.\s)?)') { $Matches[1] } else { '' }
    $line = $lead; $has = $false
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($w in ($Text.Substring($lead.Length) -split ' ')) {
        if ($has -and $line.Length + 1 + $w.Length -gt 88) { $lines.Add($line); $line = (' ' * $lead.Length) + $w }
        elseif ($has) { $line += " $w" }
        else { $line += $w; $has = $true }
    }
    $lines.Add($line)
    foreach ($l in $lines) { if ($Color) { Write-Host $l -ForegroundColor $Color } else { Write-Host $l } }
}

function Say-Title([string]$Text) {
    Write-Host ''
    Write-Host ('=' * 72)
    Say "  $Text" 'Cyan'
    Write-Host ('=' * 72)
}

# One of $Valid (a word counts by its first letter). Enter gives $Default; without one, three empty lines give ''.
function Ask([string]$Prompt, [string[]]$Valid, [string]$Default = '') {
    $empty = 0
    for ($i = 0; $i -lt 30; $i++) {
        $a = "$(Read-Host $Prompt)".Trim().ToLowerInvariant()
        if (-not $a) {
            if ($Default) { return $Default }
            $empty++
            if ($empty -ge 3) { return '' }
        }
        elseif ($Valid -contains $a) { return $a }
        elseif ($a -match '^[a-z]' -and $Valid -contains $a.Substring(0, 1)) { return $a.Substring(0, 1) }
        Write-Host "  Please type one of these: $($Valid -join ', ')"
    }
    return $Default
}

# ---- Files ------------------------------------------------------------------------------------------------------

# A full drive, made up (scripts\tests\tester.ps1): full.txt holds how many more writes fail.
function Test-MadeUpFull {
    if (-not $Hook) { return }
    $f = Join-Path $Hook 'full.txt'
    if (-not [IO.File]::Exists($f)) { return }
    $n = [int]([IO.File]::ReadAllText($f).Trim())
    if ($n -le 0) { return }
    [IO.File]::WriteAllText($f, "$($n - 1)")
    throw (New-Object IO.IOException('There is not enough space on the disk.', -2147024784))
}

function Test-FullError($Err) {
    $e = $Err.Exception
    while ($e) {
        if ($e.HResult -in -2147024784, -2147024857) { return $true }   # ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL
        $e = $e.InnerException
    }
    return $false
}

function New-Folder([string]$Path) { [void][IO.Directory]::CreateDirectory($Path) }

# On the drive itself before it counts: after a power cut a file that was only renamed can be full of zeros.
function Write-Flushed([string]$Path, [byte[]]$Bytes) {
    $f = New-Object IO.FileStream($Path, [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $f.Write($Bytes, 0, $Bytes.Length); $f.Flush($true) } finally { $f.Dispose() }
}

# Also a read-only one.
function Remove-File([string]$Path) {
    if (-not [IO.File]::Exists($Path)) { return }
    try { [IO.File]::SetAttributes($Path, [IO.FileAttributes]::Normal) } catch { }
    [IO.File]::Delete($Path)
}

# A whole file or none: a drive that is full halfway leaves the old one.
function Write-File([string]$Path, [byte[]]$Bytes) {
    New-Folder ([IO.Path]::GetDirectoryName($Path))
    $part = "$Path.part"
    try {
        Test-MadeUpFull
        Write-Flushed $part $Bytes
        Remove-File $Path
        [IO.File]::Move($part, $Path)
    }
    catch {
        try { [IO.File]::Delete($part) } catch { }
        throw
    }
}
function Write-Text([string]$Path, [string]$Text) { Write-File $Path $utf8.GetBytes($Text) }

# Does $Do; where the drive is full (or a file cannot be written) the player can make room and try again.
# $false: they went on without it.
function Invoke-WithRoom([scriptblock]$Do, [string]$What) {
    for ($i = 0; $i -lt 20; $i++) {
        try { $null = & $Do; return $true }
        catch {
            Write-Host ''
            if (Test-FullError $_) { Say "The drive $([IO.Path]::GetPathRoot($repo)) is full, so I could not write $What. Please free some space (1 GB is enough)." 'Yellow' }
            else { Say "I could not write $What. Windows says: $($_.Exception.Message)" 'Yellow' }
            if ((Ask 'Press Enter to try again, or type S and Enter to go on without it' @('s') 'again') -eq 's') { return $false }
        }
    }
    return $false
}

function Get-FreeGB([string]$Path) {
    try { return [math]::Round((New-Object IO.DriveInfo([IO.Path]::GetPathRoot($Path))).AvailableFreeSpace / 1GB, 1) } catch { return -1 }
}

# A scanner or the program that just ended may hold a file for a moment.
function Invoke-Patient([scriptblock]$Do) {
    for ($i = 0; ; $i++) {
        try { & $Do; return } catch { if ($i -ge 20) { throw }; Start-Sleep -Milliseconds 250 }
    }
}

# ---- The player's settings --------------------------------------------------------------------------------------

# Both spellings of every switch the list of tests can set.
function Get-SwitchNames($Table) {
    $names = @()
    foreach ($t in $Table.Tests) { foreach ($m in @($t.Env, $t.Both)) { if ($m) { $names += @($m.Keys) } } }
    $names = @($names | ForEach-Object { $_ -replace '^(XIAOHU|VICTORY)_', '' } | Select-Object -Unique)
    return @($names | ForEach-Object { "XIAOHU_$_"; "VICTORY_$_" })
}

# The settings of a start: the game's own ini copied, the player's file aside. After a failure nothing is aside.
function Enter-TestSettings([string[]]$Names) {
    New-Folder $work
    # Still aside from the start before (another program held the file): never put a second one over it.
    if ((Test-SettingsAside) -and -not (Restore-Settings)) { throw 'Another program holds your settings file.' }
    try {
        if ([IO.File]::Exists($gameIni)) { Write-File $keptIni ([IO.File]::ReadAllBytes($gameIni)) }
        Move-SettingsAside $Names
    }
    catch {
        if (-not [IO.File]::Exists($keptFile) -and -not [IO.File]::Exists($noneFile)) { try { Remove-File $keptIni } catch { } }
        throw
    }
}

# The player's file goes aside whole (moved, not written again) and a copy without the tests' switches takes its place.
# The copy is written before anything is moved, so a full drive changes nothing.
function Move-SettingsAside([string[]]$Names) {
    if (-not [IO.File]::Exists($settingsFile)) {
        Write-Text $noneFile "You had no victory-settings.txt before the test.`r`n"
        return
    }
    $bytes = [IO.File]::ReadAllBytes($settingsFile)
    $text = Read-VictorySettingsText $settingsFile
    $re = '^\s*(?:' + (($Names | ForEach-Object { [regex]::Escape($_) }) -join '|') + ')\s*='
    $lines = [regex]::Split($text, '(?<=\n)')
    $keep = @($lines | Where-Object { $_ -notmatch $re })
    if ($keep.Count -ne $lines.Count) { $bytes = $utf8.GetBytes(($keep -join '')) }
    Write-File $copyFile $bytes
    $next = "$settingsFile.part"
    try {
        Test-MadeUpFull
        Write-Flushed $next $bytes
        Invoke-Patient { [IO.File]::Move($settingsFile, $keptFile) }
        try { [IO.File]::Move($next, $settingsFile) } catch { [IO.File]::Move($keptFile, $settingsFile); throw }
    }
    catch {
        try { [IO.File]::Delete($next) } catch { }
        throw
    }
}

function Test-SettingsAside { return [IO.File]::Exists($keptFile) -or [IO.File]::Exists($noneFile) -or [IO.File]::Exists($keptIni) }

function Test-IniChanged {
    return [IO.File]::Exists($keptIni) -and [IO.File]::Exists($gameIni) -and
        [Convert]::ToBase64String([IO.File]::ReadAllBytes($keptIni)) -cne [Convert]::ToBase64String([IO.File]::ReadAllBytes($gameIni))
}

# Whether the settings are others than the game got (somebody saved in the F1 menu).
function Test-SettingsChanged {
    if (Test-IniChanged) { return $true }
    if (-not [IO.File]::Exists($keptFile) -and -not [IO.File]::Exists($noneFile)) { return $false }
    $now = if ([IO.File]::Exists($settingsFile)) { [Convert]::ToBase64String([IO.File]::ReadAllBytes($settingsFile)) } else { '' }
    $gave = if ([IO.File]::Exists($keptFile) -and [IO.File]::Exists($copyFile)) { [Convert]::ToBase64String([IO.File]::ReadAllBytes($copyFile)) } else { '' }
    return $now -cne $gave
}

# Names for settings the player may want back, new ones each time: tester-results\your-other-settings-<time>.
function Get-OtherName { return Join-Path $work "your-other-settings-$((Get-Date).ToString('yyyyMMdd-HHmmss', $inv))" }

# Keeps the settings as they are now, before the player's own come back. Returns the files made.
function Save-OtherSettings {
    $name = Get-OtherName
    if ([IO.File]::Exists($settingsFile)) { Write-File "$name.txt" ([IO.File]::ReadAllBytes($settingsFile)); "$name.txt" }
    if (Test-IniChanged) { Write-File "$name.ini" ([IO.File]::ReadAllBytes($gameIni)); "$name.ini" }
}

# Everything as it was. $true when it is.
function Restore-Settings {
    try {
        if ([IO.File]::Exists($keptIni) -and [IO.Directory]::Exists([IO.Path]::GetDirectoryName($gameIni)) -and
            (-not [IO.File]::Exists($gameIni) -or (Test-IniChanged))) {
            Invoke-Patient { Write-File $gameIni ([IO.File]::ReadAllBytes($keptIni)) }
        }
        if ([IO.File]::Exists($keptFile)) {
            Invoke-Patient { Remove-File $settingsFile }
            Invoke-Patient { [IO.File]::Move($keptFile, $settingsFile) }
        }
        elseif ([IO.File]::Exists($noneFile)) {
            Invoke-Patient { Remove-File $settingsFile }
        }
        foreach ($f in $noneFile, $copyFile, $keptIni, "$settingsFile.part") { Remove-File $f }
        return $true
    }
    catch {
        Say "I could not put your settings file back yet. Windows says: $($_.Exception.Message)" 'Yellow'
        if ([IO.File]::Exists($keptFile)) {
            Say 'Your settings are safe. Close the game and other programs, then start TEST-FOR-US.cmd again: it puts them back first. They are here:'
            Write-Host "  $keptFile"
        }
        return $false
    }
}

# What may be said about them now: no promise that is not true.
function Get-SettingsWord {
    if (Test-SettingsAside) { return 'Your settings are not back yet: please close the game and start TEST-FOR-US.cmd once more.' }
    return 'Your settings are as they were.'
}

# ---- This PC ----------------------------------------------------------------------------------------------------

# Fast and slow cores, and the main monitor's real size, from Windows itself.
function Get-CoresAndScreen {
    $r = @{ Fast = 0; Slow = 0; Halves = $false; Width = 0; Height = 0; Hz = 0 }
    try {
        Add-Type -Namespace XiaohuTester -Name Native -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError = true)]
public static extern bool GetLogicalProcessorInformationEx(int relation, byte[] buffer, ref int length);
[DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr window);
[DllImport("user32.dll")] public static extern int ReleaseDC(IntPtr window, IntPtr dc);
[DllImport("gdi32.dll")] public static extern int GetDeviceCaps(IntPtr dc, int index);
'@
        $len = 0
        [void][XiaohuTester.Native]::GetLogicalProcessorInformationEx(0, $null, [ref]$len)
        if ($len -gt 0) {
            $buf = New-Object byte[] $len
            if ([XiaohuTester.Native]::GetLogicalProcessorInformationEx(0, $buf, [ref]$len)) {
                $cores = @()
                for ($at = 0; $at + 10 -le $len; ) {
                    $size = [BitConverter]::ToInt32($buf, $at + 4)
                    if ($size -le 0) { break }
                    $cores += , @([int]$buf[$at + 9], ($buf[$at + 8] -band 1))   # efficiency class, two threads
                    $at += $size
                }
                $top = ($cores | ForEach-Object { $_[0] } | Measure-Object -Maximum).Maximum
                $fast = @($cores | Where-Object { $_[0] -eq $top })
                $r.Fast = $fast.Count
                $r.Slow = $cores.Count - $fast.Count
                $r.Halves = @($fast | Where-Object { $_[1] -eq 1 }).Count -eq $fast.Count
            }
        }
        $dc = [XiaohuTester.Native]::GetDC([IntPtr]::Zero)
        if ($dc -ne [IntPtr]::Zero) {
            $r.Width = [XiaohuTester.Native]::GetDeviceCaps($dc, 118)    # DESKTOPHORZRES: real pixels
            $r.Height = [XiaohuTester.Native]::GetDeviceCaps($dc, 117)
            $r.Hz = [XiaohuTester.Native]::GetDeviceCaps($dc, 116)
            [void][XiaohuTester.Native]::ReleaseDC([IntPtr]::Zero, $dc)
        }
    } catch { }
    return $r
}

# The first of $Names that has a value in the settings file, else ''.
function Get-Setting($Map, [string[]]$Names) {
    foreach ($n in $Names) { if ($Map.Contains($n) -and "$($Map[$n])".Trim()) { return "$($Map[$n])".Trim() } }
    return ''
}

function Read-LauncherIni {
    $ini = @{}
    try {
        $p = Join-Path $repo 'launcher.ini'
        if ([IO.File]::Exists($p)) { foreach ($l in [IO.File]::ReadAllLines($p)) { if ($l -match '^\s*([a-z_]+)\s*=(.*)$') { $ini[$Matches[1]] = $Matches[2].Trim() } } }
    } catch { }
    return $ini
}

# How many pictures are shown for each one the game draws in this mode, as the launcher's scripts work it out; 0 = off.
function Get-FrameGenTimes($Pc, $Map, [string]$Mode) {
    if ($Mode -eq '16') { return 0 }
    $type = Get-Setting $Map @('VICTORY_MENU_FG_TYPE')
    if ($type -eq 'vfg') { return 0 }
    # What is saved, as this PC starts with it: by whoever makes it.
    $starts = {
        param([int]$Saved, [bool]$FsrPath)
        (Resolve-FrameGenTimes $Saved $(if ($type) { $type } else { 'auto' }) $FsrPath ([int64]$Pc.CardMB) ((Get-NamedLine 'FG_NO_8GB_CAP' $Map $null) -eq '1') { [int]$Pc.Hz } (Test-FgSavedX $Map $null)).Times
    }
    # A GTX 16: only what the player chose, never the mode's.
    if (Test-Gtx16Fsr $Pc.CardName $Map) {
        $own = Get-Setting $Map @('XIAOHU_FRAME_GENERATION', 'VICTORY_FRAMEGEN_X', 'VICTORY_MENU_FRAMEGEN', 'VICTORY_FRAMEGEN', 'VICTORY_FRAME_GENERATION')
        if ($own -match '^([2-6])x?$') { return & $starts ([int]$Matches[1]) $true }
        return $(if ($own -match '^(1x?|on|true|yes)$') { 2 } else { 0 })
    }
    # Older cards: the launcher leaves frame generation out.
    if ((Test-CardWithoutDlss $Pc.CardName) -and $Pc.Card -ne 'intel' -and -not (Test-AmdFsr4Card $Pc.CardName)) { return 0 }
    $x = if ($Mode -eq '2') { 0 } else { 2 }
    if ($x -and $type -notin 'fsr', 'fsr4' -and $Pc.CardName -match 'RTX\s*50\d\d' -and ($Pc.CardMB -le 0 -or $Pc.CardMB -ge 8704)) { $x = 4 }
    if ($x -and $Pc.Card -eq 'nvidia' -and $env:GTA6_FRAMEGEN_X -match '^[2-6]$') { $x = [int]$env:GTA6_FRAMEGEN_X }
    $menu = Get-Setting $Map @('VICTORY_MENU_FRAMEGEN')
    if ($menu -match '^[2-6]$') { $x = [int]$menu } elseif ($menu -eq '1') { $x = [math]::Max(2, $x) } elseif ($menu) { $x = 0 }
    return & $starts $x ($Pc.Card -ne 'nvidia' -or $type -in 'fsr', 'fsr4')
}

function Read-Pc {
    if ($Hook) { return ConvertTo-Table (ConvertFrom-Json ([IO.File]::ReadAllText((Join-Path $Hook 'pc.json')))) }
    $map = Read-VictorySettingsMap $settingsFile
    $pc = @{ CardName = ''; Card = ''; CardMB = 0; Driver = ''; RamGB = 0; CpuName = ''; Cpu = ''; FastCores = 0; SlowCores = 0; FastHalves = $false
        Threads = [Environment]::ProcessorCount; Width = 0; Height = 0; Hz = 0; Window = $true; VSync = $false; Windows = ''; GameDir = '' }
    $card = Get-SelectedCard (Get-NamedLine 'ADAPTER' $map)
    if ($card) { $pc.CardName = "$($card.Name)"; $pc.CardMB = [int64]$card.DedicatedMB; $pc.Driver = "$($card.DriverVersion)" }
    $pc.Card = if (Test-AmdCard $pc.CardName) { 'amd' } elseif (Test-IntelCard $pc.CardName) { 'intel' } elseif (Test-NvidiaCard $pc.CardName) { 'nvidia' } else { '' }
    try { $pc.RamGB = [math]::Round((Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 5).TotalPhysicalMemory / 1GB, 1) } catch { }
    try {
        $cpu = Get-CimInstance Win32_Processor -OperationTimeoutSec 5 | Select-Object -First 1
        $pc.CpuName = ("$($cpu.Name)" -replace '\s+', ' ').Trim()
        $pc.Cpu = if ("$($cpu.Manufacturer) $($cpu.Name)" -match 'Intel') { 'intel' } elseif ("$($cpu.Manufacturer) $($cpu.Name)" -match 'AMD') { 'amd' } else { '' }
    } catch { }
    $c = Get-CoresAndScreen
    $pc.FastCores = $c.Fast; $pc.SlowCores = $c.Slow; $pc.FastHalves = $c.Halves
    $pc.Width = $c.Width; $pc.Height = $c.Height; $pc.Hz = $c.Hz
    try { $pc.Windows = "$([Environment]::OSVersion.Version)" } catch { }
    # Full screen chosen (F1 menu, launcher, Alt+Enter), or the box "fill the screen" set by hand: the window is not ours to change.
    $display = Get-Setting $map @('XIAOHU_DISPLAY_MODE', 'VICTORY_DISPLAY_MODE')
    $vsync = Get-Setting $map @('XIAOHU_VSYNC', 'VICTORY_VSYNC')
    try {
        foreach ($l in [IO.File]::ReadAllLines($gameIni)) {
            if ($l -match '^\s*display_mode\s*=\s*(\S+)') { if (-not $display) { $display = $Matches[1] } }
            elseif ($l -match '^\s*vsync\s*=\s*(\S+)') { if (-not $vsync) { $vsync = $Matches[1] } }
        }
    } catch { }
    $pc.VSync = $vsync -in '1', 'on', 'true', 'yes'
    $fill = Get-Setting $map @('XIAOHU_FLIP_COVER', 'VICTORY_FLIP_COVER')
    # ("windowed" is a window asked for: the program then keeps it, whatever the test's switch says.)
    $pc.Window = ($display -in '', 'automatic', 'auto', 'default') -and -not $fill -and (Read-LauncherIni)['flip_cover'] -ne 'off'
    return $pc
}

function Test-Wide169($Pc) {
    if ($Pc.Height -le 0) { return $false }
    $a = [double]$Pc.Width / $Pc.Height
    return $a -gt 1.76 -and $a -lt 1.80 -and $Pc.Height -le 2160
}

# Whether the row's `Who` fits this PC. A word this script does not know never fits.
function Test-Who($Who, $Pc) {
    foreach ($k in $Who.Keys) {
        $w = $Who[$k]
        $ok = switch ($k) {
            'Card' { $Pc.Card -eq $w }
            'CardName' { $Pc.CardName -match $w }
            'CardMBBelow' { $Pc.CardMB -gt 0 -and $Pc.CardMB -lt $w }
            'RamGBFrom' { $Pc.RamGB -ge $w }
            'Cpu' { $Pc.Cpu -eq $w }
            'SlowCores' { $Pc.SlowCores -eq $w }
            'FastCoresFrom' { $Pc.FastCores -ge $w }
            'FastHalves' { [bool]$Pc.FastHalves -eq $w }
            'FrameGenFrom' { $Pc.FrameGen -ge $w }
            'FrameGenTo' { $Pc.FrameGen -le $w }
            'Wide169' { (Test-Wide169 $Pc) -eq $w }
            'Window' { [bool]$Pc.Window -eq $w }
            'NoVSync' { (-not $Pc.VSync) -eq $w }
            default { $false }
        }
        if (-not $ok) { return $false }
    }
    return $true
}

# The rows this PC is offered: it fits, the program knows every switch, the files are there, not done yet.
function Select-Tests($Table, $Pc, [string]$ExeText, [string[]]$Done) {
    $out = @()
    foreach ($t in $Table.Tests) {
        if ($Done -contains $t.Id -or -not (Test-Who $t.Who $Pc)) { continue }
        $names = @($t.Env.Keys); if ($t.Both) { $names += @($t.Both.Keys) }
        if (@($names | Where-Object { $ExeText.IndexOf($_, [StringComparison]::Ordinal) -lt 0 }).Count) { continue }
        if (@($t.Files | Where-Object { $_ -and -not (Test-Path -Path (Join-Path ([Management.Automation.WildcardPattern]::Escape($repo)) $_)) }).Count) { continue }
        if (("$($t.Both.Values)" -match '\{fresh\}') -and -not (Test-FreshPlace $Pc.GameDir)) { continue }
        if ($t.FreeGB) { $free = Get-FreeGB $Pc.GameDir; if ($free -ge 0 -and $free -lt $t.FreeGB) { continue } }
        $out += $t
        if ($out.Count -ge $Table.Offer) { break }
    }
    return , $out
}

# The program refuses a shader folder below a Xiaohu folder (its marker file). And Windows must let us make one there.
function Test-FreshPlace([string]$GameDir) {
    if (-not $GameDir -or -not [IO.Directory]::Exists($GameDir)) { return $false }
    for ($d = $GameDir; $d; $d = [IO.Path]::GetDirectoryName($d)) {
        foreach ($m in '.xiaohu-root', '.victory-root') { if ([IO.File]::Exists((Join-Path $d $m))) { return $false } }
    }
    try { $try = Join-Path $GameDir "$freshName$PID"; New-Folder $try; [IO.Directory]::Delete($try) } catch { return $false }
    return $true
}

# ---- What is remembered between two starts of this script -------------------------------------------------------

function ConvertTo-Table($o) {
    if ($o -is [Management.Automation.PSCustomObject]) { $h = @{}; foreach ($p in $o.PSObject.Properties) { $h[$p.Name] = ConvertTo-Table $p.Value }; return $h }
    if ($o -is [Array]) { return , @($o | ForEach-Object { ConvertTo-Table $_ }) }
    return $o
}

function Save-State($s) {
    try { Write-Text $stateFile (ConvertTo-Json $s -Depth 12) }
    catch { if (-not $script:stateWarned) { $script:stateWarned = $true; Say 'The drive is full. I go on, but please do not close this window: I could not go on later.' 'Yellow' } }
}
function Read-State {
    # (Only the .part: the PC went off between taking the old one away and naming the new one.)
    foreach ($f in $stateFile, "$stateFile.part") {
        try { if ([IO.File]::Exists($f)) { return ConvertTo-Table (ConvertFrom-Json ([IO.File]::ReadAllText($f))) } } catch { }
    }
    return $null
}
function Get-Stamp { return (Get-Date).ToString('yyyy-MM-dd HH:mm:ss', $inv) }
function Read-Stamp([string]$t) { return [datetime]::ParseExact($t, 'yyyy-MM-dd HH:mm:ss', $inv) }

# Deletes the empty shader folders this script made, by the names in its own notes only.
function Remove-Fresh([string]$Path) {
    try {
        if (-not $Path -or [IO.Path]::GetFileName($Path) -notlike "$freshName*" -or -not [IO.Directory]::Exists($Path)) { return }
        if ((New-Object IO.DirectoryInfo($Path)).Attributes -band [IO.FileAttributes]::ReparsePoint) { return }
        Invoke-Patient { [IO.Directory]::Delete($Path, $true) }
    } catch {
        Say 'One folder of the test could not be deleted. You can delete it yourself:' 'Yellow'
        Write-Host "  $Path"
    }
}

# The shader folders of a session. They are large: they go as soon as the logs are kept.
function Remove-SessionFresh($s) {
    foreach ($t in @($s.tests)) { foreach ($st in @($t.starts)) { if ($st.fresh) { Remove-Fresh $st.fresh; $st.fresh = '' } } }
}

# Shader folders of a test that never went on (its Xiaohu folder was deleted or replaced in between). Only whole names
# of this script: xiaohu-test-shaders-<day>-<time>-<1 or 2>.
function Remove-LostFresh([string]$GameDir) {
    try {
        foreach ($d in [IO.Directory]::GetDirectories($GameDir, "$freshName*")) {
            if ([IO.Path]::GetFileName($d) -match "^$freshName\d{8}-\d{6}-[12]`$") { Remove-Fresh $d }
        }
    } catch { }
}

function Remove-Session($s) {
    if ($s) {
        Remove-SessionFresh $s
        try { if ($s.folder -and [IO.Path]::GetDirectoryName($s.folder) -eq $work -and [IO.Directory]::Exists($s.folder)) { [IO.Directory]::Delete($s.folder, $true) } } catch { }
    }
    foreach ($f in $stateFile, "$stateFile.part") { try { Remove-File $f } catch { } }
}

# ---- One start of the game --------------------------------------------------------------------------------------

function Get-LogDirs {
    $d = @(); if (Get-Command Get-XiaohuLogSearchDirs -ErrorAction SilentlyContinue) { $d += @(Get-XiaohuLogSearchDirs $env:LOCALAPPDATA) }
    if ($env:TEMP) { $d += (Join-Path $env:TEMP 'victory-logs') }
    return @($d | Where-Object { $_ -and [IO.Directory]::Exists($_) } | Select-Object -Unique)
}
# Check again on resume because older sessions may include unrelated paths.
function Test-RunLogName([string]$Path) {
    return [IO.Path]::GetFileName($Path) -match '^(?:xiaohu-v3|victory-nvidia)-[0-9]{8}-[0-9]{6}-[0-9]+\.log$'
}
function Get-NewLogs($s, [datetime]$From, [datetime]$To) {
    $found = @()
    $old = @($s.tests | ForEach-Object { $_.starts } | ForEach-Object { $_.runs } | ForEach-Object { $_.logs })
    foreach ($d in Get-LogDirs) {
        foreach ($f in (New-Object IO.DirectoryInfo($d)).GetFiles('*.log')) {
            if ((Test-RunLogName $f.Name) -and $f.CreationTime -ge $From.AddSeconds(-2) -and $f.CreationTime -le $To -and $old -notcontains $f.FullName) { $found += $f }
        }
    }
    return @($found | Sort-Object CreationTime | ForEach-Object { $_.FullName })
}

# The logs of a start nobody saw the end of: the first ones after it began. Later ones are of starts the player made
# without this script.
function Get-InterruptedLogs($s, [datetime]$Began) {
    $all = @(Get-NewLogs $s $Began $Began.AddMinutes(10))
    if (-not $all.Count) { return }
    $first = [IO.File]::GetCreationTime($all[0])
    $all | Where-Object { ([IO.File]::GetCreationTime($_) - $first).TotalSeconds -le 60 }
}

function Get-RunningGame {
    if ($Hook) { return @() }
    return @(Get-GameProcesses)
}

# The variables of one start. Returns what was there before.
function Set-StartVariables([hashtable]$Want, [string[]]$Names) {
    $before = @{}
    foreach ($n in @($Names) + @($Want.Keys)) { if (-not $before.ContainsKey($n)) { $before[$n] = [Environment]::GetEnvironmentVariable($n) } }
    foreach ($n in $Names) { Set-ProcessVariable $n $null }
    foreach ($n in $Want.Keys) { Set-ProcessVariable $n $Want[$n] }
    return $before
}
# (A plain $null reaches .NET as an empty text, which newer versions keep as an empty variable.)
function Set-ProcessVariable([string]$Name, $Value) {
    if ("$Value") { [Environment]::SetEnvironmentVariable($Name, "$Value") } else { [Environment]::SetEnvironmentVariable($Name, [NullString]::Value) }
}

# Starts the game as the launcher does and waits until it is closed. What it prints is not shown: it names the switches.
function Start-Game([string]$Mode) {
    $play = if ($Hook) { Join-Path $Hook 'play.ps1' } else { Join-Path $PSScriptRoot 'play-gta6-framegen.ps1' }
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = (Get-Process -Id $PID).Path
    $psi.Arguments = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$play`" " + $(if ($Mode -eq '16') { '-Ram16' } else { "-Mode $Mode" })
    $psi.WorkingDirectory = $repo
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $tail = New-Object 'System.Collections.Generic.Queue[string]'
    $saves = ''
    $p = [Diagnostics.Process]::Start($psi)
    try {
        $p.StandardInput.Close()
        $err = $p.StandardError.ReadToEndAsync()
        while ($null -ne ($line = $p.StandardOutput.ReadLine())) {
            $tail.Enqueue($line); if ($tail.Count -gt 40) { [void]$tail.Dequeue() }
            if ($saves) { continue }
            if ($line.StartsWith('Saves backed up')) { $saves = 'copied' }
            elseif ($line.StartsWith('Saves NOT backed up')) {
                $saves = 'NOT copied'
                Say 'Your saves could NOT be copied this time (perhaps the drive is full). If you want to be safe, close the game now.' 'Yellow'
            }
        }
        $p.WaitForExit()
        foreach ($l in ("$($err.Result)" -split "`r?`n")) { if ($l.Trim()) { $tail.Enqueue($l) } }
        return @{ Code = $p.ExitCode; Tail = @($tail.ToArray()); Saves = $saves }
    } finally { $p.Dispose() }
}

# The launcher bundles logs of its own after a crash; ours are in the zip already, so that one goes again.
function Get-LauncherZips { return @((New-Object IO.DirectoryInfo($repo)).GetFiles('xiaohu-v3-logs-*.zip') | ForEach-Object { $_.FullName }) }

function Invoke-Start($s, $row, $start, [string[]]$Names) {
    $want = @{ VICTORY_REPORT_DETAILS = '1'; VICTORY_DRIVER_ADVICE_SHOWN = '1'; VICTORY_PREBUILD_HANDLED = '1'; VICTORY_PREBUILD_MODE = 'common'; VICTORY_MENU_RESTART = $null }
    foreach ($k in $s.launch.Keys) { $want[$k] = $s.launch[$k] }
    if ($row.Both) { foreach ($k in $row.Both.Keys) { $want[$k] = "$($row.Both[$k])".Replace('{fresh}', "$($start.fresh)") } }
    $own = if ($start.with) { $row.Env } else { $row.Without }
    if ($own) { foreach ($k in $own.Keys) { $want[$k] = "$($own[$k])" } }

    if (-not (Invoke-WithRoom { Enter-TestSettings $Names } 'a copy of your settings')) { return $null }
    $run = @{ began = (Get-Stamp); outcome = 'running'; exit = $null; minutes = 0; settingsChanged = $false; saves = ''; logs = @(); collected = $false }
    $start.runs = @($start.runs) + $run
    Save-State $s
    $zips = @(Get-LauncherZips)
    $before = Set-StartVariables $want $Names
    $began = Get-Date
    $got = @{ Code = -1; Tail = @(); Saves = '' }
    $other = @()
    try {
        $got = Start-Game $s.mode
        # Save & Restart in the F1 menu goes on in a new window, which needs some seconds to start the game.
        $mark = Join-Path "$($env:LOCALAPPDATA)" 'victory\menu-restarted.txt'
        if (-not $Hook -and [IO.File]::Exists($mark) -and [IO.File]::GetLastWriteTime($mark) -gt $began) {
            for ($i = 0; $i -lt 45 -and -not @(Get-RunningGame).Count; $i++) { Start-Sleep -Seconds 2 }
        }
        while (@(Get-RunningGame).Count) { Start-Sleep -Seconds 2 }
    }
    finally {
        foreach ($k in $before.Keys) { Set-ProcessVariable $k $before[$k] }
        try { $run.settingsChanged = [bool](Test-SettingsChanged); if ($run.settingsChanged) { $other = @(Save-OtherSettings) } } catch { }
        [void](Restore-Settings)
    }
    if ($run.settingsChanged) {
        Say "The settings were changed during this start (F1 menu). $(Get-SettingsWord)$(if ($other.Count) { ' The changed ones are kept here:' })"
        foreach ($f in $other) { Write-Host "  $f" }
    }
    $run.saves = "$($got.Saves)"
    $run.exit = $got.Code
    $run.minutes = [math]::Round(((Get-Date) - $began).TotalMinutes, 1)
    $run.logs = @(Get-NewLogs $s (Read-Stamp $run.began) (Get-Date))
    $run.outcome = if ($got.Code -eq 0) { 'quit' } elseif ($run.logs.Count) { 'ended with an error' } else { 'did not start' }
    foreach ($z in (Get-LauncherZips)) { if ($zips -notcontains $z) { try { [IO.File]::Delete($z) } catch { } } }
    $script:lastTail = $got.Tail
    Save-State $s
    return $run
}

# ---- The questions ----------------------------------------------------------------------------------------------

function Ask-AfterCrash {
    Say 'The game did not end in the normal way. That is not your fault: it is what we want to know about. What did you see?'
    Say '  1. The game closed by itself, or it froze'
    Say '  2. The whole screen went black, or the PC started again'
    Say '  3. I closed it myself, all was fine'
    $a = Ask 'Type 1, 2 or 3' @('1', '2', '3')
    return $(switch ($a) { '2' { 'black screen or restart' } '3' { 'closed by the player' } '1' { 'crash or freeze' } default { 'ended with an error, no answer' } })
}

function Ask-Questions([int]$Number) {
    $q = @{}
    Write-Host ''
    Say 'Three short questions about the start you just played.'
    Write-Host ''
    Say 'Question 1: was the game smooth?'
    Say '  1. Very smooth    2. Good    3. It stuttered    4. Very bad    5. No play this time'
    $q.smooth = switch (Ask 'Type 1 to 5' @('1', '2', '3', '4', '5')) { '1' { 'very smooth' } '2' { 'good' } '3' { 'it stuttered' } '4' { 'very bad' } '5' { 'did not get that far' } default { 'no answer' } }
    Write-Host ''
    Say 'Question 2: did you see or hear anything wrong? A few words are enough. Nothing wrong: just press Enter. (Please write no names.)'
    $w = "$(Read-Host 'What was wrong')".Trim()
    if ($w.Length -gt 600) { $w = $w.Substring(0, 600) }
    $q.wrong = if ($w) { $w } else { 'nothing' }
    Write-Host ''
    if ($Number -eq 1) {
        Say 'Question 3: how was it against the game on other days?'
        Say '  1. Better    2. The same    3. Worse    4. I cannot say'
        $q.better = switch (Ask 'Type 1 to 4' @('1', '2', '3', '4')) { '1' { 'better than on other days' } '2' { 'the same as on other days' } '3' { 'worse than on other days' } '4' { 'cannot say' } default { 'no answer' } }
    }
    else {
        Say 'Question 3: which of the two starts was better?'
        Say '  1. The first    2. The second    3. No difference    4. I cannot say'
        $q.better = switch (Ask 'Type 1 to 4' @('1', '2', '3', '4')) { '1' { 'the first start' } '2' { 'the second start' } '3' { 'no difference' } '4' { 'cannot say' } default { 'no answer' } }
    }
    return $q
}

# ---- The logs, without private things ---------------------------------------------------------------------------

# Protect-Text changes nothing in a line without a slash, an at sign, a name or one of its own words ($ctx.Look): such lines go
# straight through (a log has 20,000 lines and more).
function New-Cleaner([string]$GameDir) {
    $ctx = New-PrivacyContext @($GameDir) @()
    return @{ Ctx = $ctx; Look = (New-Object regex($ctx.Look, ([Text.RegularExpressions.RegexOptions]'IgnoreCase, Compiled'))) }
}
# Two things REPORT shows the player and we need not have: the name of the headphones ("Sam's AirPods"), and the names
# of the other programs that use the most memory (their sizes stay).
function Hide-Extra([string]$Line) {
    if ($Line.Contains('endpoint opened')) { $Line = $Line -replace '(endpoint opened.*?\bname=).*?(?= flow=\d|$)', '$1<sound device>' }
    if ($Line -match 'largest now: |event 2004: ') {
        $one = { param($p) if ($p -match '^(?:victory|xiaohu) ') { $p } elseif ($p -match ' (\d[\d.,]* [KMGT]B(?: \(at [\d:]+\))?)$') { "a program $($Matches[1])" } else { 'a program' } }
        $Line = [regex]::Replace($Line, '(largest now: |event 2004: )([^;]*)', { param($m) $m.Groups[1].Value + (@($m.Groups[2].Value -split ', ' | ForEach-Object { & $one $_ }) -join ', ') })
    }
    return $Line
}
function Protect-Line([string]$Line, $Cleaner) {
    $l = $Line
    if ($l.IndexOf([char]27) -ge 0) { $l = $l -replace '\x1b\[[0-9;]*[A-Za-z]', '' }
    $l = Hide-Extra $l
    if ($Cleaner.Look.IsMatch($l)) { return Protect-Text $l $Cleaner.Ctx }
    return $l
}

# $OnlyHead: the lines of the launcher (#) and the last 300, for the window's copy of a log that is there itself.
function Copy-CleanLog([string]$From, [string]$To, $Cleaner, [switch]$OnlyHead) {
    New-Folder ([IO.Path]::GetDirectoryName($To))
    Test-MadeUpFull
    $in = New-Object IO.StreamReader((New-Object IO.FileStream($From, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')), $utf8)
    $size = $in.BaseStream.Length
    $out = $null
    try {
        $out = New-Object IO.StreamWriter($To, $false, $utf8)
        $last = New-Object 'System.Collections.Generic.Queue[string]'
        $at = [int64]0; $cut = $false
        while ($null -ne ($line = $in.ReadLine())) {
            $at += $line.Length + 1
            if ($OnlyHead) {
                if ($line.StartsWith('#')) { $c = Protect-Line $line $Cleaner; if ($null -ne $c) { $out.WriteLine($c) } }
                else { $last.Enqueue($line); if ($last.Count -gt 300) { [void]$last.Dequeue() } }
                continue
            }
            # A log of hundreds of megabytes: its beginning and its end.
            if ($size -gt 64MB -and $at -gt 16MB -and $at -lt $size - 40MB) {
                if (-not $cut) { $cut = $true; $out.WriteLine('... (the middle of this large log is left out) ...') }
                continue
            }
            $c = Protect-Line $line $Cleaner
            if ($null -ne $c) { $out.WriteLine($c) }
        }
        foreach ($l in $last) { $c = Protect-Line $l $Cleaner; if ($null -ne $c) { $out.WriteLine($c) } }
    }
    finally { $in.Dispose(); if ($out) { $out.Dispose() } }
}

# The logs and REPORT's report of one try, cleaned, into the session's folder. Again when it did not work the first time.
function Save-Logs($s, $t, [int]$Number, $start, $run, [int]$Try, $Cleaner) {
    if ($run.collected) { return }
    $name = "$($t.id)-start$Number$(if ($Try -gt 1) { "-try$Try" })"
    $logs = @($run.logs | Where-Object { Test-RunLogName $_ })
    $own = @($logs | Where-Object { [IO.Path]::GetFileName($_) -like 'xiaohu-v3-*' })
    $seen = @{}
    foreach ($l in $logs) {
        if (-not [IO.File]::Exists($l)) { continue }
        $window = $own.Count -and $own -notcontains $l
        $to = "$name$(if ($window) { '-window' })"
        $seen[$to] = 1 + $seen[$to]   # Save & Restart in the F1 menu makes more than one of a kind.
        Copy-CleanLog $l (Join-Path $s.folder "zip\logs\$to$(if ($seen[$to] -gt 1) { "-$($seen[$to])" }).log") $Cleaner -OnlyHead:$window
    }
    if ($start.fresh) {
        foreach ($f in 'compiling.txt', 'compile-crashes.txt') {
            $at = Join-Path $start.fresh $f
            if ([IO.File]::Exists($at)) { Copy-CleanLog $at (Join-Path $s.folder "zip\logs\$name-$f") $Cleaner }
        }
    }
    $log = @($logs | Where-Object { [IO.File]::Exists($_) }) | Sort-Object { [IO.File]::GetLastWriteTime($_) } | Select-Object -Last 1
    if ($log -and -not ($Hook -and [IO.File]::Exists((Join-Path $Hook 'noreport.txt')))) {
        $env:VICTORY_REPORT_DETAILS = '1'
        $said = @(); $old = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
        try { $said = @(& (Get-Process -Id $PID).Path -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'report.ps1') -Log $log -NoSave 2>$null) } catch { }
        $ErrorActionPreference = $old
        $said = @($said | ForEach-Object { Protect-Line "$_" $Cleaner })
        if ($said.Count) { Write-Text (Join-Path $s.folder "zip\reports\$name.txt") (($said -join "`r`n") + "`r`n") }
    }
    $run.collected = $true
}

# ---- The zip ----------------------------------------------------------------------------------------------------

function Format-Answers($s) {
    $o = New-Object System.Collections.Generic.List[string]
    $o.Add("Xiaohu $($s.version), tests of $($s.began)")
    $o.Add('')
    foreach ($t in $s.tests) {
        $o.Add("== $($t.id): $($t.title)")
        $o.Add("   switches of the start WITH: $($t.switches)")
        if ($t.without) { $o.Add("   switches of the start WITHOUT: $($t.without)") }
        if ($t.both) { $o.Add("   both starts had: $($t.both)") }
        if ($t.skipped) { $o.Add("   not finished: $($t.skipped)") }
        $n = 0
        foreach ($st in @($t.starts)) {
            $n++
            if (-not @($st.runs).Count) { continue }
            $o.Add("   start $n, $(if ($st.with) { 'WITH' } else { 'WITHOUT' })")
            if ($st.before) { $o.Add("      step before the start: $($st.before)") }
            $k = 0
            foreach ($r in @($st.runs)) { $k++; $o.Add("      try ${k}: $($r.began), $($r.minutes) minutes, $($r.outcome), exit code $($r.exit)$(if ($r.saves) { ", saves $($r.saves)" })$(if ($r.settingsChanged) { ', settings were changed in the game' })") }
            if ($st.answers) {
                $o.Add("      smooth: $($st.answers.smooth)")
                $o.Add("      anything wrong: $($st.answers.wrong)")
                $o.Add("      which was better: $($st.answers.better)")
            }
        }
        $o.Add('')
    }
    return @($o)
}

function Format-Pc($s) {
    $p = $s.pc
    return @(
        "version:    $($s.version)"
        "card:       $($p.CardName), $($p.CardMB) MB, driver $($p.Driver)"
        "memory:     $($p.RamGB) GB"
        "processor:  $($p.CpuName), $($p.FastCores) fast and $($p.SlowCores) slow cores, $($p.Threads) threads"
        "monitor:    $($p.Width)x$($p.Height), $($p.Hz) Hz; plays in a window: $($p.Window); V-Sync: $(if ($p.VSync) { 'on' } else { 'off' })"
        "mode:       $($s.mode); frame generation $(if ($p.FrameGen) { "$($p.FrameGen)x" } else { 'off' })"
        "windows:    $($p.Windows)"
    )
}

# The zip's path, '' when it could not be made.
function New-ResultZip($s) {
    if (-not $script:privacyOk) {
        Say 'The privacy filter is missing or damaged. No zip was made. Restore scripts\report.ps1 from the release, then run TEST-FOR-US.cmd again and type Z. Your answers and logs are kept.' 'Yellow'
        return ''
    }
    $cleaner = New-Cleaner "$($s.pc.GameDir)"
    $script:packed = ''
    Say 'Collecting the logs. This takes a minute or two ...'
    $kept = Invoke-WithRoom {
        if ($cleaner) {
            foreach ($t in $s.tests) {
                $n = 0
                foreach ($st in @($t.starts)) { $n++; $k = 0; foreach ($r in @($st.runs)) { $k++; Save-Logs $s $t $n $st $r $k $cleaner } }
            }
        }
    } 'the logs'
    if ($kept) { Remove-SessionFresh $s; Save-State $s }
    $made = Invoke-WithRoom {
        $clean = { param($lines) (@($lines | ForEach-Object { Protect-Text "$_" $cleaner.Ctx }) -join "`r`n") + "`r`n" }
        $zipDir = Join-Path $s.folder 'zip'
        Write-Text (Join-Path $zipDir 'answers.txt') (& $clean (Format-Answers $s))
        Write-Text (Join-Path $zipDir 'pc.txt') (& $clean (Format-Pc $s))
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $zip = Join-Path $repo "Xiaohu-test-$([IO.Path]::GetFileName($s.folder)).zip"
        $part = "$zip.part"
        try {
            Test-MadeUpFull
            if ([IO.File]::Exists($part)) { [IO.File]::Delete($part) }
            [IO.Compression.ZipFile]::CreateFromDirectory($zipDir, $part)
            if ([IO.File]::Exists($zip)) { [IO.File]::Delete($zip) }
            [IO.File]::Move($part, $zip)
        }
        catch { try { [IO.File]::Delete($part) } catch { }; throw }
        $script:packed = $zip
    } 'the zip'
    if ($made) { return $script:packed }
    return ''
}

# ---- The way through --------------------------------------------------------------------------------------------

function Find-GameDir($Pc) {
    $ok = { param($d) try { $d -and [IO.File]::Exists((Join-Path $d 'game_scarlett_master.exe')) -and ([IO.File]::Exists((Join-Path $d 'shaders.rpf')) -or [IO.File]::Exists((Join-Path $d 'MicrosoftGame.config'))) } catch { $false } }
    if ($Hook) { return "$($Pc.GameDir)" }
    $txt = Join-Path $repo 'game_dir.txt'
    if ([IO.File]::Exists($txt)) {
        $d = "$([IO.File]::ReadAllLines($txt) | Select-Object -First 1)".Trim().Trim('"')
        if (& $ok $d) { return $d }
    }
    Say 'Looking for the game ...'
    # The launcher's own search (this folder's neighbours, then every drive); -Check starts nothing.
    $old = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    try {
        foreach ($l in @(& (Get-Process -Id $PID).Path -NoProfile -NonInteractive -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'play-gta6-framegen.ps1') -Check 2>$null)) {
            if ("$l" -match '^game:\s+(.+)\\game_scarlett_master\.exe\s*$') { return $Matches[1] }
        }
    } catch { } finally { $ErrorActionPreference = $old }
    return ''
}

# How the player starts the game: the launcher's saved mode and boxes.
function Get-StartMode {
    $m = (Read-LauncherIni)['mode']
    if ($m -in '1', '2', '3', '4', '5', '6', '7', '9', '16') { return $m }
    return '3'
}
function Get-LaunchVariables($Pc) {
    $ini = Read-LauncherIni
    $map = Read-VictorySettingsMap $settingsFile
    $v = @{ XIAOHU_LAUNCHED_BY = 'xiaohu-launcher' }
    if (-not (Get-Setting $map @('XIAOHU_UPSCALER_SCALE', 'VICTORY_UPSCALER_SCALE', 'VICTORY_MENU_DLSS'))) { $v.GTA6_RENDER_SCALE = $(if ($ini['render_scale'] -eq 'high') { '0.75' } else { '0.58' }) }
    if ($ini['flip_cover'] -eq 'off' -and -not (Get-Setting $map @('XIAOHU_FLIP_COVER', 'VICTORY_FLIP_COVER'))) { $v.XIAOHU_FLIP_COVER = '0' }
    if ($ini['pipeline_lru_cap'] -eq 'on' -and $Pc.Card -eq 'nvidia' -and -not (Get-Setting $map @('XIAOHU_PIPELINE_LRU_CAP', 'VICTORY_PIPELINE_LRU_CAP'))) { $v.XIAOHU_PIPELINE_LRU_CAP = '2000' }
    return $v
}
$modeNames = [ordered]@{
    '1' = 'Series X 1440p with frame generation'; '2' = 'Series X 1440p, no frame generation'; '3' = 'Series S 1080p with frame generation'
    '5' = 'EXTREME Series S 1080p'; '6' = 'EXTREME Series X 1440p'; '7' = 'LOW SPEC, for 8 GB cards'; '8' = 'PCs with 16 GB of memory'; '9' = 'Series X 1080p with frame generation'
}

# $true: go on with the tests. $false: stop here and pack.
function Invoke-Test($s, $t, $row, [string[]]$Names) {
    while ($true) {
        $number = 1
        foreach ($st in $t.starts) { if ($st.finished) { $number++ } }
        if ($number -gt 2) { return $true }
        $start = $t.starts[$number - 1]
        Say-Title "$($t.title): $(if ($number -eq 1) { 'first' } else { 'second' }) start"
        $needs = if ($row.FreeGB) { $row.FreeGB } else { 0 }
        if ("$($row.Both.Values)" -match '\{fresh\}' -and -not $start.fresh) {
            $free = Get-FreeGB $s.pc.GameDir
            if ($free -ge 0 -and $free -lt $needs) {
                Say "This test needs $needs GB free on the drive $([IO.Path]::GetPathRoot($s.pc.GameDir)), and there are $free GB. We leave it out. No problem." 'Yellow'
                $t.skipped = "too little free space ($free GB)"; Save-State $s
                return $true
            }
            $start.fresh = Join-Path $s.pc.GameDir ("$freshName{0}-{1}" -f [IO.Path]::GetFileName($s.folder), $number)
            Save-State $s
            if (-not (Invoke-WithRoom { Test-MadeUpFull; New-Folder $start.fresh } 'the folder for the shaders')) { $t.skipped = 'no shader folder could be made'; Save-State $s; return $true }
        }
        elseif ($start.fresh) { try { New-Folder $start.fresh } catch { } }
        if ($row.Before -and -not $start.before) {
            Say "First, before this start: $($row.Before)"
            $start.before = if ((Ask 'Done? Press Enter. To leave this step out, type S and Enter' @('s') 'done') -eq 's') { 'left out' } else { 'done' }
            Write-Host ''
        }
        Say 'In the game, please do this:'
        $i = 0
        foreach ($step in $(if ($row.Steps) { $row.Steps } else { $usualSteps })) { $i++; Say "  $i. $step" 'White' }
        Write-Host ''
        Say 'Please change nothing in the F1 menu during the test, and leave this window open. A photo of these steps with your phone helps.'
        Say 'If the game freezes: wait one minute, then press Alt+F4. If that does not help, press Ctrl+Shift+Esc and end victory.exe there. Then come back to this window.'
        Write-Host ''
        if ((Ask 'Press Enter to start the game, or type Q and Enter to stop the tests' @('q') 'go') -eq 'q') { return $false }
        while (@(Get-RunningGame).Count) { if ((Ask 'The game is still running. Please close it, then press Enter (Q = stop)' @('q') 'go') -eq 'q') { return $false } }
        Say 'The game starts now. It can take some minutes until you see it. This window waits.'
        $run = Invoke-Start $s $row $start $Names
        if (-not $run) { $t.skipped = 'the settings could not be copied'; Save-State $s; return $true }
        try { [Console]::Beep(660, 200) } catch { }
        if (-not (Complete-Run $s $t $row $number $start $run)) { return $false }
        if ($t.skipped) { return $true }
    }
}

# After the game has ended (or a window was closed in the middle): what was it, the questions, the logs.
# $true: go on.
function Complete-Run($s, $t, $row, [int]$Number, $start, $run) {
    Write-Host ''
    if ($run.outcome -eq 'did not start') {
        Say 'The game did not start. That is not your fault. It said:' 'Yellow'
        foreach ($l in @($script:lastTail | Where-Object { $_ -and $_ -notmatch 'XIAOHU_|VICTORY_' } | Select-Object -Last 5)) { Write-Host "    $l" }
        $a = Ask 'Press Enter to try this start again, or type S and Enter to leave this test out' @('s') 'again'
        if ($a -eq 's') { $t.skipped = 'the game did not start'; Save-State $s }
        return $true
    }
    if ($run.outcome -eq 'ended with an error') { $run.outcome = Ask-AfterCrash; Save-State $s }
    $crashed = $run.outcome -in 'crash or freeze', 'black screen or restart'
    $tries = if ($row.Tries) { [int]$row.Tries } else { 1 }
    $crashes = @($start.runs | Where-Object { $_.outcome -in 'crash or freeze', 'black screen or restart' }).Count
    if ($crashed -and $crashes -lt $tries) {
        Write-Host ''
        Say "Thank you, that helps us. Please start the same thing again; it often gets further then. (Start $($crashes + 1) of at most $tries.)"
        if ((Ask 'Press Enter to go on, or type S and Enter if you have had enough of this start' @('s') 'go') -ne 's') { return $true }
    }
    $start.answers = Ask-Questions $Number
    $start.finished = $true
    Save-State $s
    if ($script:privacyOk) {
        Say 'Thank you. One moment, I am keeping the log ...'
        try {
            $cleaner = New-Cleaner "$($s.pc.GameDir)"
            $k = 0
            foreach ($r in @($start.runs)) { $k++; Save-Logs $s $t $Number $start $r $k $cleaner }
            if ($start.fresh) { Remove-Fresh $start.fresh; $start.fresh = '' }
        } catch { }   # Tried again when the zip is made, where a full drive is spoken about.
        Save-State $s
    }
    if ($crashed) {
        Write-Host ''
        Say "$(Get-SettingsWord)$(if ($run.saves -eq 'copied') { ' Your saves were copied before this start.' })"
        return (Ask 'Press Enter to go on with the tests, or type Q and Enter to stop here' @('q') 'go') -ne 'q'
    }
    return $true
}

function New-Session($Table, [string]$Version, $Rows, $Pc, [string]$Mode, $Launch) {
    $s = @{ version = $Version; began = (Get-Stamp); folder = (Join-Path $work (Get-Date).ToString('yyyyMMdd-HHmmss', $inv)); mode = $Mode; launch = $Launch; pc = $Pc; tests = @() }
    foreach ($row in $Rows) {
        $first = (Get-Random -Minimum 0 -Maximum 2) -eq 1
        $words = { param($m) if ($m) { (@($m.Keys | Sort-Object | ForEach-Object { "$_=$($m[$_])" }) -join ' ') } else { '' } }
        $s.tests += @{ id = $row.Id; title = $row.Title; switches = (& $words $row.Env); without = (& $words $row.Without); both = (& $words $row.Both); skipped = ''; starts = @(
                @{ with = $first; finished = $false; fresh = ''; before = ''; runs = @(); answers = $null }
                @{ with = (-not $first); finished = $false; fresh = ''; before = ''; runs = @(); answers = $null }) }
    }
    return $s
}

# A window that was closed, or a PC that went off, in the middle of a test. Returns the session to go on with, or $null.
# 'pack' in $script:afterResume: make the zip now.
function Resume-Session($Table, [string]$Version) {
    $script:afterResume = ''
    if (Test-SettingsAside) {
        $changed = $false
        try { $changed = (Test-IniChanged) -or ([IO.File]::Exists($settingsFile) -and (Test-SettingsChanged)) } catch { }
        if ($changed) {
            Say 'The last test was interrupted, and your settings were changed after it began. Which ones do you want?'
            Say '  1. The settings from before the test'
            Say '  2. The settings as they are now'
            $keepNow = (Ask 'Type 1 or 2' @('1', '2')) -eq '2'
            # The other ones stay in a file, so that nothing is lost.
            try {
                if (-not $keepNow) { $other = @(Save-OtherSettings) }
                else {
                    $name = Get-OtherName; $other = @()
                    if (Test-IniChanged) { [IO.File]::Move($keptIni, "$name.ini"); $other += "$name.ini" }
                    if ([IO.File]::Exists($keptFile)) { [IO.File]::Move($keptFile, "$name.txt"); $other += "$name.txt" }
                    Remove-File $noneFile
                }
                if ($other.Count) { Say 'The other ones are kept here:'; foreach ($f in $other) { Write-Host "  $f" } }
            } catch { Say 'I could not do that. Please close other programs and start TEST-FOR-US.cmd again.' 'Yellow'; $script:leaveSettings = $true; return $null }
        }
        if (-not (Restore-Settings)) { return $null }
        Say 'The last test was interrupted. Your settings are in order again.' 'Green'
    }
    $s = Read-State
    if (-not $s -or -not $s.tests) { return $null }
    $ids = @($Table.Tests | ForEach-Object { $_.Id })
    if ($s.version -ne $Version -or @($s.tests | Where-Object { $ids -notcontains $_.id }).Count) {
        # Two starts with two versions of the game say nothing together; what was made with the old one still helps.
        $runs = @($s.tests | ForEach-Object { $_.starts } | ForEach-Object { $_.runs } | Where-Object { $_ })
        if (-not $runs.Count) { Remove-Session $s; return $null }
        foreach ($r in $runs) {
            if ($r.outcome -eq 'running') { $r.outcome = 'interrupted, then the game was updated'; $r.logs = @(Get-InterruptedLogs $s (Read-Stamp $r.began)) }
        }
        Say 'The game was updated since your last test, so that test cannot go on. I make the zip from what we have. For the tests of the new version, start TEST-FOR-US.cmd again.'
        $script:afterResume = 'pack'
        return $s
    }
    Write-Host ''
    Say 'Last time the tests did not come to their end. Welcome back!'
    foreach ($t in $s.tests) {
        $row = $Table.Tests | Where-Object { $_.Id -eq $t.id } | Select-Object -First 1
        for ($n = 1; $n -le 2; $n++) {
            $start = $t.starts[$n - 1]
            $run = @($start.runs) | Select-Object -Last 1
            if (-not $run -or $run.outcome -ne 'running') { continue }
            $began = Read-Stamp $run.began
            $run.logs = @(Get-InterruptedLogs $s $began)
            Say 'What happened in that last start?'
            Say '  1. I closed this window or the game, or I switched the PC off'
            Say '  2. The game froze or closed by itself'
            Say '  3. The screen went black, or the PC started again by itself'
            $a = Ask 'Type 1, 2 or 3' @('1', '2', '3')
            if ($a -in '2', '3') {
                $run.outcome = if ($a -eq '2') { 'crash or freeze' } else { 'black screen or restart' }
                if (-not (Complete-Run $s $t $row $n $start $run)) { $script:afterResume = 'pack' }
            }
            else {
                $run.outcome = 'window closed, start made again'
                # Half full it would make the new start shorter: an empty one, and the step before the start once more.
                if ($start.fresh) { Remove-Fresh $start.fresh; $start.fresh = ''; $start.before = '' }
            }
            Save-State $s
        }
    }
    if ($script:afterResume) { return $s }
    Write-Host ''
    switch (Ask 'Press Enter to go on. Or type Z: make the zip from what we have, N: forget it and begin again' @('z', 'n') 'go') {
        'z' { $script:afterResume = 'pack' }
        'n' { Remove-Session $s; return $null }
    }
    return $s
}

# One window at a time: a second one would put the settings back while the first one's game runs. Windows frees the
# file by itself when the window is closed or the PC goes off.
function Enter-OneWindow {
    try {
        New-Folder $work
        $script:lock = New-Object IO.FileStream((Join-Path $work 'open.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None, 1, [IO.FileOptions]::DeleteOnClose)
    } catch {
        for ($e = $_.Exception; $e; $e = $e.InnerException) { if ($e.HResult -eq -2147024864) { return $false } }   # ERROR_SHARING_VIOLATION
    }
    return $true
}

function Invoke-Main {
    $version = ''; try { $version = "$([IO.File]::ReadAllText((Join-Path $repo 'VERSION')))".Trim() } catch { }
    Say-Title "Xiaohu $version - help us test"
    Say 'Thank you for helping! We can try the game on only one PC. Yours tells us what we cannot find out ourselves.'
    if (-not (Enter-OneWindow)) {
        $script:leaveSettings = $true
        Say 'TEST-FOR-US.cmd is open in another window already. Please go on there; you can close this one.' 'Yellow'; return 0
    }
    Say 'One test takes about half an hour or more, because the game starts two times. You can stop after any start: what you did until then helps us too.'
    if (-not $Hook -and -not (Get-Command Read-VictorySettingsText, Get-GameProcesses, Get-SelectedCard -ErrorAction SilentlyContinue)) {
        Say 'A file is missing: scripts\launch-checks.ps1. Please extract the whole zip again, then start TEST-FOR-US.cmd from there.' 'Yellow'; return 1
    }
    try { New-Folder $work; $probe = Join-Path $work 'write.test'; [IO.File]::WriteAllText($probe, 'x'); [IO.File]::Delete($probe) }
    catch {
        if (Test-FullError $_) { Say 'The drive of this folder is full. Please free 1 GB, then start TEST-FOR-US.cmd again.' 'Yellow' }
        else { Say 'Windows does not let me write in this folder. Please move the whole Xiaohu folder to another place, for example C:\Games, and start TEST-FOR-US.cmd there.' 'Yellow' }
        return 1
    }
    while (@(Get-RunningGame).Count) {
        if ((Ask 'The game is running. Please close it, then press Enter (Q = not now)' @('q') 'go') -eq 'q') {
            # Nothing is put back under a running game.
            $script:leaveSettings = $true
            if (Test-SettingsAside) { Say (Get-SettingsWord) 'Yellow' }
            return 0
        }
    }
    $table = Import-PowerShellDataFile -LiteralPath (Join-Path $PSScriptRoot 'tester-tests.psd1')
    $names = Get-SwitchNames $table
    $exe = if ($Hook) { Join-Path $repo 'target\release\victory.exe' } else { Resolve-XiaohuExe $repo 'release' }
    if (-not $exe -or -not [IO.File]::Exists($exe)) {
        if (Test-SettingsAside) { [void](Restore-Settings) }
        Say 'The game program (victory.exe) is not in this folder. Please extract the whole zip again. If it is gone again, look in your virus scanner.' 'Yellow'; return 1
    }

    $s = Resume-Session $table $version
    if (Test-SettingsAside) { return 1 }
    if (-not $s) {
        Say 'Looking at your PC ...'
        $pc = Read-Pc
        $pc.GameDir = Find-GameDir $pc
        if (-not $pc.GameDir) { Say 'I cannot find the game. Please start it once with PLAY_FRAMEGEN.cmd, then come back here.' 'Yellow'; return 1 }
        $mode = Get-StartMode
        $map = Read-VictorySettingsMap $settingsFile
        if (-not $pc.ContainsKey('FrameGen')) { $pc.FrameGen = Get-FrameGenTimes $pc $map $mode }
        Write-Host ''
        Say "  Card:       $($pc.CardName)$(if ($pc.CardMB -gt 0) { ", $([math]::Round($pc.CardMB / 1024)) GB" })"
        Say "  Processor:  $($pc.CpuName)$(if ($pc.SlowCores) { " ($($pc.FastCores) fast and $($pc.SlowCores) slow cores)" })"
        Say "  Memory:     $([math]::Round($pc.RamGB)) GB"
        Say "  Monitor:    $($pc.Width) x $($pc.Height), $($pc.Hz) Hz"
        Write-Host ''
        $shown = if ($mode -eq '16') { '8' } elseif ($mode -eq '4') { '1' } else { $mode }
        Say "The tests start the game in the way you play: mode $shown, $($modeNames[$shown])."
        $a = Ask 'Press Enter if that is right, or type M and Enter to choose another mode' @('m') 'yes'
        if ($a -eq 'm') {
            foreach ($k in $modeNames.Keys) { Say "  $k. $($modeNames[$k])" }
            $a = Ask 'Which mode do you play' @($modeNames.Keys) $shown
            $mode = if ($a -eq '8') { '16' } else { $a }
            if (-not $Hook) { $pc.FrameGen = Get-FrameGenTimes $pc $map $mode }
        }
        Remove-LostFresh $pc.GameDir
        $done = @()
        if ([IO.File]::Exists($doneFile)) { $done = @([IO.File]::ReadAllLines($doneFile) | Where-Object { $_ -like "$version *" } | ForEach-Object { ($_ -split ' ')[1] }) }
        $exeText = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($exe))
        $rows = Select-Tests $table $pc $exeText $done
        $exeText = $null
        Write-Host ''
        if (-not $rows.Count) {
            Say $(if ($done.Count) { 'You have done all the tests we have for your PC in this version. Thank you! Please look again in the next version.' }
                else { 'In this version we have no test for a PC like yours. Thank you for asking! Please look again in the next version.' }) 'Green'
            return 0
        }
        Say $(if ($rows.Count -eq 1) { 'This test helps us most on your PC:' } else { 'These tests help us most on your PC:' })
        $i = 0
        foreach ($r in $rows) {
            $i++
            Write-Host ''
            Say "  $i. $($r.Title) (about $($r.Minutes) minutes)" 'White'
            Say "     $($r.Text)"
            Say "     What could happen: $(if ($r.Risk) { $r.Risk } else { $usualRisk })"
            if ($r.FreeGB) { Say "     It needs $($r.FreeGB) GB of space beside the game's files for a while. The folder is deleted afterwards." }
        }
        Write-Host ''
        Say 'How it goes: the game starts two times. One start has our change, the other has not. I do not tell you which one it is, so that you only say what you see. After each start there are three short questions.'
        Say 'If the game freezes or closes, you lose what you played since your last save. Very rarely the whole PC has to start again, so please save your work in other programs first. Your saves are copied before every start (I tell you if that does not work), and your settings are put back as they were. Nothing is sent to anybody by itself.'
        Say 'Please leave this window open during a test. If it was closed or the PC went off, start TEST-FOR-US.cmd once more: it puts your settings back and deletes what the test has made.'
        Write-Host ''
        $valid = @('q'); $prompt = 'Press Enter to begin, or type Q and Enter for not now'
        if ($rows.Count -gt 1) { $valid = @('1', '2', 'q'); $prompt = "Press Enter to do both (about $($rows[0].Minutes + $rows[1].Minutes) minutes), type 1 or 2 to do only that one, or Q for not now" }
        $a = Ask $prompt $valid 'all'
        if ($a -eq 'q') { Say 'No problem. Come back when you like.'; return 0 }
        if ($a -ne 'all') { $rows = @($rows[[int]$a - 1]) }
        $s = New-Session $table $version $rows $pc $mode (Get-LaunchVariables $pc)
        Save-State $s
    }

    if (-not $script:afterResume) {
        foreach ($t in $s.tests) {
            if ($t.skipped) { continue }
            $row = $table.Tests | Where-Object { $_.Id -eq $t.id } | Select-Object -First 1
            if (-not (Invoke-Test $s $t $row $names)) { break }
        }
    }
    if (-not @($s.tests | ForEach-Object { $_.starts } | Where-Object { @($_.runs).Count }).Count) {
        Remove-Session $s
        Say "No test was made, so there is nothing to send. $(Get-SettingsWord) Thank you all the same!"
        return 0
    }
    Say-Title 'The zip'
    $zip = New-ResultZip $s
    if (-not $zip) {
        if (-not $script:privacyOk) { return 1 }
        Say 'The zip could not be made. Your answers and the logs are kept. Start TEST-FOR-US.cmd again when there is room, and type Z.' 'Yellow'
        return 1
    }
    $finished = @($s.tests | Where-Object { $_.starts[0].finished -and $_.starts[1].finished } | ForEach-Object { "$($s.version) $($_.id)" })
    try { if ($finished.Count) { [IO.File]::AppendAllText($doneFile, ($finished -join "`r`n") + "`r`n") } } catch { }
    Remove-Session $s
    Write-Host ''
    Say 'All done. Thank you, that was a great help!' 'Green'
    Write-Host ''
    Say "$(Get-SettingsWord) One thing is left: please send us this file, in the place where you got this test from:"
    Write-Host ''
    Write-Host "  $zip" -ForegroundColor White
    Write-Host ''
    Say "It is $([math]::Round((New-Object IO.FileInfo($zip)).Length / 1MB, 1)) MB. It holds the logs of the game, your answers, and what kind of PC you have. It also says if a program that draws over games was open (for example Discord). Your name and the names of your folders are taken out. You can open it and look."
    if (-not $Hook) { try { Start-Process explorer.exe "/select,`"$zip`"" } catch { } }
    return 0
}

$code = 1
try { $code = Invoke-Main }
catch {
    Write-Host ''
    Say 'Something in this script went wrong. That is our fault, not yours. Please send us these two lines:' 'Yellow'
    $line = $_.InvocationInfo.ScriptLineNumber; $said = "$($_.Exception.Message)"
    try { if ($script:privacyOk) { $said = Protect-Text $said (New-PrivacyContext @()) } } catch { }
    Write-Host "  $said"
    Write-Host "  tester.ps1, line $line"
}
finally {
    if (-not $script:leaveSettings -and (Test-SettingsAside)) { [void](Restore-Settings) }
    if ($script:lock) { $script:lock.Dispose() }
}
exit $code
