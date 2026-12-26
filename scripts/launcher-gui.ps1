# Xiaohu Launcher: Xiaohu-Launcher.cmd starts this. A WPF window (Windows PowerShell 5.1 and PowerShell 7, nothing
# to install, no compiled code) for what PLAY_FRAMEGEN.cmd, PLAY_16GB.cmd and REPORT.cmd do in a console. ASCII only.
#
#   PLAY      starts PLAY_FRAMEGEN.cmd <mode> (or PLAY_16GB.cmd) in its own console window: that .cmd's handling of the
#             F1 menu's restart marker (%LOCALAPPDATA%\victory\menu-restarted.txt), VICTORY_MENU_RESTART,
#             VICTORY_REPORT_DETAILS and its choice of pwsh stay exactly as they are, and its messages still show.
#   THIS PC   read in the background when the window opens (scripts\launch-checks.ps1, scripts\cpu-check.ps1, and
#             play-gta6-framegen.ps1's way of finding the game folder), with a recommended mode.
#   SETTINGS  mirrors the in-game F1 settings menu (loaded dynamically from `victory.exe settings-schema`, labels from
#             `locales\*.json`), reading and writing victory-settings.txt beside PLAY_FRAMEGEN.cmd as plain UTF-8
#             without a byte-order mark and with CRLF line ends; foreign keys and comments are kept in place.
#   REPORT    scripts\report.ps1 run as REPORT.cmd runs it, its text shown with a Copy button.
# The last mode chosen is kept in launcher.ini beside PLAY_FRAMEGEN.cmd (not in victory-settings.txt: every
# VICTORY_ line there goes to the game as a switch and into each log's first line).
#
#   scripts\launcher-gui.ps1                         the window
#   scripts\launcher-gui.ps1 -SelfTest               headless self-test: parses AST/ASCII, loads JSON schema fixture,
#                                                    builds the F1 settings model (no window), round-trips
#                                                    victory-settings.txt and launcher.ini on a TEMP copy; exit 0 = ok
#   scripts\launcher-gui.ps1 -SelfTest -Preview x.png  also builds and renders the window off-screen into x.png
#   scripts\launcher-gui.ps1 -Snapshot <dir>         off-screen PNG render of every tab and Settings page (no window)
param(
    [switch]$SelfTest,
    [string]$SchemaFixture = '',
    [string]$Preview = '',
    # With -Preview: the window's size in pixels at 100 % (960x520 is a 1920x1080 screen at 200 %).
    [string]$PreviewSize = '1200x800',
    [ValidateSet('Play', 'System', 'Saves', 'Mods', 'Controller', 'Settings', 'Report', 'Help')][string]$PreviewPage = 'Play',
    [ValidateSet('', 'medium', 'high')][string]$PreviewRenderScale = '',
    [ValidateSet('', 'on', 'off')][string]$PreviewFlipCover = '',
    # Off-screen snapshot mode: renders all tabs and Settings pages to PNGs in this folder without showing a window
    # and without writing to any settings file.
    [string]$Snapshot = '',
    [double]$SnapshotScale = 1.0,
    [string]$SnapshotLang = '',
    [int]$SnapshotWidth = 1200,
    [int]$SnapshotHeight = 800,
    [string]$SnapshotSettings = '',
    [string]$SnapshotExe = '',
    # Test-only snapshot overrides: pretend a Windows build, driver version, and optional card name for off-screen renders.
    [int]$SnapshotWinBuild = 0,
    [string]$SnapshotDriver = '',
    [string]$SnapshotCard = '',
    [string]$SnapshotModsRoot = '',
    [string]$SnapshotLog = '',
    [string]$SnapshotUpdateBanner = '',
    # With -SelfTest: leave the report run out (it reads the newest log; it never saves or touches the clipboard).
    [switch]$NoReport,
    # With -SelfTest: optional injected temporary root for all self-test writes (defaults to [IO.Path]::GetTempPath()).
    [string]$SelfTestTempRoot = '',
    # Tests only: the real window, shown off-screen without taking the focus, closed after this many seconds; prints what
    # it read (exit 0 when This PC was read).
    [int]$CloseAfter = 0
)
$ErrorActionPreference = 'Stop'
$scripts = $PSScriptRoot
$repo = Split-Path $scripts -Parent
$script:ReadOnlyMode = [bool]$Snapshot
$script:SettingsFileOverride = if ($Snapshot -and $SnapshotSettings) { $SnapshotSettings } else { '' }
try { . (Join-Path $scripts 'launch-checks.ps1') } catch { }
$script:XiaohuVersion = if (Get-Command Get-XiaohuVersion -ErrorAction SilentlyContinue) { Get-XiaohuVersion $repo } else { '' }
$script:XiaohuBrand = if ($script:XiaohuVersion) { "Xiaohu v$($script:XiaohuVersion)" } else { 'Xiaohu' }
$script:LauncherTitle = "$($script:XiaohuBrand) Launcher"

function Show-Fatal([string]$Text) {
    try {
        if (-not $Snapshot -and -not $SelfTest) {
            $dir = Join-Path $env:LOCALAPPDATA 'victory\logs'
            New-Item -ItemType Directory -Force $dir | Out-Null
            [IO.File]::WriteAllText((Join-Path $dir 'launcher-error.txt'), $Text, (New-Object Text.UTF8Encoding($false)))
        }
    } catch { }
    Write-Host $Text
    if (-not $SelfTest -and -not $Snapshot) {
        try { [void][System.Windows.MessageBox]::Show($Text, $script:LauncherTitle) } catch { }
    }
}

# ---- Files and names --------------------------------------------------------------------------------------------

$SettingsName = 'victory-settings.txt'
# The folder the settings file belongs in: PLAY_FRAMEGEN.cmd's (play-foxhound.ps1 reads <repo>\victory-settings.txt).
# Only the self-test points it elsewhere (a TEMP copy).
$script:SettingsDir = $repo
$IniName = 'launcher.ini'
$DefaultSettingsHeader = "# Saved by $($script:XiaohuBrand) F1 settings menu; applied over play settings at start (empty = unset)."

# Public release repository constants (single source for automatic update checks; generic User-Agent only).
$UpdateLatestApiUrl = 'https://api.github.com/repos/larpxiaohu/xiaohu-launcher/releases/latest'
$UpdateReleasesPageUrl = 'https://github.com/larpxiaohu/xiaohu-launcher/releases'
$UpdateUserAgent = 'Xiaohu-Launcher'
$UpdateCheckIniKey = 'update_last_check_utc'
$UpdateCheckIntervalHours = 24.0

# Keys managed by the F1 menu: populated dynamically from `victory.exe settings-schema` (never hand-copied).
$script:ManagedKeys = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)

# A game folder holds the executable and its data (play-gta6-framegen.ps1's Test-GameDir, the same test).
function Test-GameDir([string]$d) {
    try {
        if (-not $d -or -not (Test-Path -LiteralPath (Join-Path $d 'game_scarlett_master.exe'))) { return $false }
        return (Test-Path -LiteralPath (Join-Path $d 'shaders.rpf')) -or (Test-Path -LiteralPath (Join-Path $d 'MicrosoftGame.config'))
    } catch { return $false }
}

# cmd.exe in its own window, in $Dir. Not Start-Process: it takes its -WorkingDirectory for a pattern, so in a folder
# called "[Repack] Xiaohu" every button failed with "the wildcard path did not resolve to a file".
function Start-CmdWindow([string]$Arguments, [string]$Dir, [switch]$Hidden) {
    $psi = New-Object Diagnostics.ProcessStartInfo($env:ComSpec, $Arguments)
    $psi.WorkingDirectory = $Dir
    $psi.UseShellExecute = $true
    if ($Hidden) { $psi.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden }
    return [Diagnostics.Process]::Start($psi)
}

# Writes plain UTF-8 (no BOM) through a unique sibling temp file, flushed to disk and atomically renamed into place
# (with bounded retries for antivirus sharing locks). Never falls back to a destructive in-place overwrite.
function Write-AtomicUtf8File([string]$Path, [string]$Content) {
    $dir = [IO.Path]::GetDirectoryName($Path)
    if ($dir -and -not (Test-Path -LiteralPath $dir -PathType Container)) {
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
    }
    $bytes = (New-Object Text.UTF8Encoding($false)).GetBytes($Content)
    $tmp = Join-Path $dir ("{0}.{1}.{2}.tmp" -f [IO.Path]::GetFileName($Path), $PID, ([Guid]::NewGuid().ToString('N').Substring(0, 8)))
    try {
        $fs = New-Object IO.FileStream($tmp, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        try {
            $fs.Write($bytes, 0, $bytes.Length)
            $fs.Flush($true)
        } finally {
            $fs.Dispose()
        }
        $delays = @(2, 4, 8, 16, 32)
        for ($attempt = 0; ; $attempt++) {
            try {
                if (Test-Path -LiteralPath $Path) {
                    [IO.File]::Replace($tmp, $Path, [NullString]::Value)
                } else {
                    [IO.File]::Move($tmp, $Path)
                }
                break
            } catch [IO.IOException], [UnauthorizedAccessException] {
                if ($attempt -ge $delays.Count) { throw }
                Start-Sleep -Milliseconds $delays[$attempt]
            }
        }
    } finally {
        if (Test-Path -LiteralPath $tmp -PathType Leaf) {
            Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
        }
    }
}

# $Otherwise is for a source tree, which builds its victory.exe; a release brought one along, so there it was taken away.
function Get-NoEngineText([string]$Otherwise, [switch]$Short) {
    if (-not (Get-Command Test-ReleaseFolder -ErrorAction SilentlyContinue) -or -not (Test-ReleaseFolder $repo)) { return $Otherwise }
    return (Get-StartText $(if ($Short) { 'exe_missing_short' } else { 'exe_missing' }))
}

# Why something could not be saved in Xiaohu's folder: that the folder may not be written, where that is it, else $Before
# and Windows' own words.
function Get-SaveFailureText($ErrorRecord, [string]$Before, [string]$Dir = $repo) {
    $denied = $false
    for ($e = $ErrorRecord.Exception; $e; $e = $e.InnerException) { if ($e -is [UnauthorizedAccessException]) { $denied = $true; break } }
    if ($denied -and (Get-Command Get-FolderRefusedText -ErrorAction SilentlyContinue)) {
        $text = Get-FolderRefusedText $Dir $Dir
        if ($text) { return $text }
    }
    return "$Before$($ErrorRecord.Exception.Message)"
}

# game_dir.txt as play-gta6-framegen.ps1 writes it when it asks: the whole path, UTF-8 without a byte-order mark.
function Save-GameDir([string]$Dir, [string]$Folder) {
    if ($script:ReadOnlyMode) { throw 'refusing to write game_dir.txt in read-only snapshot mode' }
    if (-not (Test-GameDir $Folder)) { return '' }
    $full = (Resolve-Path -LiteralPath $Folder).Path
    Write-AtomicUtf8File (Join-Path $Dir 'game_dir.txt') $full
    return $full
}

# ---- victory-settings.txt ---------------------------------------------------------------------------------------
# Lines as play-foxhound.ps1 reads them: ^\s*(VICTORY_[A-Z0-9_]+)\s*=(.*)$ (its -match, so any case), the value
# trimmed, the last line of a name wins, an empty value unsets the switch. Every other line (the F1 menu's comment,
# notes) is kept as it is.

function ConvertTo-SettingEntry([string]$Line) {
    if ($Line -match '^\s*((?:VICTORY|XIAOHU)_[A-Z0-9_]+)\s*=(.*)$') {
        return [pscustomobject]@{ Kind = 'setting'; Name = $Matches[1]; Value = $Matches[2].Trim(); Raw = $Line; Changed = $false }
    }
    return [pscustomobject]@{ Kind = 'text'; Name = ''; Value = ''; Raw = $Line; Changed = $false }
}

# The file's lines (an empty list where there is no file); $Info gets Bom/Exists.
# Decodes UTF-16LE/BE BOM, UTF-8 BOM, and plain UTF-8 so files edited by PowerShell `>` or Notepad survive intact.
function Read-SettingsFile([string]$Path, [hashtable]$Info = @{}) {
    $list = New-Object System.Collections.ArrayList
    $Info.Bom = $false; $Info.Exists = $false
    if (Test-Path -LiteralPath $Path -PathType Leaf) {
        $Info.Exists = $true
        $text = if (Get-Command Read-VictorySettingsText -ErrorAction SilentlyContinue) {
            Read-VictorySettingsText $Path $Info
        } else {
            $bytes = [IO.File]::ReadAllBytes($Path)
            if ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFF -and $bytes[1] -eq 0xFE) {
                $Info.Bom = $true
                [Text.Encoding]::Unicode.GetString($bytes, 2, $bytes.Length - 2)
            } elseif ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFE -and $bytes[1] -eq 0xFF) {
                $Info.Bom = $true
                [Text.Encoding]::BigEndianUnicode.GetString($bytes, 2, $bytes.Length - 2)
            } else {
                $start = 0
                if ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF) { $start = 3; $Info.Bom = $true }
                (New-Object Text.UTF8Encoding($false)).GetString($bytes, $start, $bytes.Length - $start)
            }
        }
        $lines = @($text -split "`n")
        if ($lines.Count -and $lines[$lines.Count - 1] -eq '') { $lines = @($lines | Select-Object -First ($lines.Count - 1)) }
        foreach ($l in $lines) { [void]$list.Add((ConvertTo-SettingEntry ($l -replace "`r", ''))) }
    }
    return , $list
}

# Writes the lines back: only ever a file named exactly victory-settings.txt, plain UTF-8 (no byte-order mark), CRLF.
# Through a flushed temp file beside it, so a crash or power cut never leaves half a file.
function Write-SettingsFile([string]$Path, $Entries) {
    if ($script:ReadOnlyMode) { throw 'refusing to write settings file in read-only snapshot mode' }
    if ([IO.Path]::GetFileName($Path) -cne $SettingsName) { throw "refusing to write '$Path': the settings file is named $SettingsName" }
    $sb = New-Object Text.StringBuilder
    foreach ($e in $Entries) {
        $line = if ($e.Kind -eq 'setting' -and $e.Changed) { "$($e.Name)=$($e.Value)" } else { $e.Raw }
        [void]$sb.Append($line).Append("`r`n")
    }
    Write-AtomicUtf8File $Path $sb.ToString()
}

# NAME=value set: the last line of that name changed in place (where the game looks), earlier ones of it removed;
# a new name goes at the end.
function Set-SettingEntry($Entries, [string]$Name, [string]$Value) {
    $Name = $Name.ToUpperInvariant()
    $at = @(for ($i = 0; $i -lt $Entries.Count; $i++) { if ($Entries[$i].Kind -eq 'setting' -and $Entries[$i].Name -ieq $Name) { $i } })
    if ($at.Count) {
        $last = $Entries[$at[$at.Count - 1]]
        $last.Name = $Name; $last.Value = $Value; $last.Changed = $true
        for ($k = $at.Count - 2; $k -ge 0; $k--) { $Entries.RemoveAt($at[$k]) }
        return 'changed'
    }
    [void]$Entries.Add([pscustomobject]@{ Kind = 'setting'; Name = $Name; Value = $Value; Raw = ''; Changed = $true })
    return 'added'
}

# One line removed: the one written as $Raw (else the last of $Name).
function Remove-SettingEntry($Entries, [string]$Raw, [string]$Name) {
    for ($i = $Entries.Count - 1; $i -ge 0; $i--) {
        if ($Entries[$i].Kind -eq 'setting' -and $Entries[$i].Raw -ceq $Raw -and $Raw) { $Entries.RemoveAt($i); return $true }
    }
    for ($i = $Entries.Count - 1; $i -ge 0; $i--) {
        if ($Entries[$i].Kind -eq 'setting' -and $Entries[$i].Name -ieq $Name) { $Entries.RemoveAt($i); return $true }
    }
    return $false
}

# "Remove selected" on a line. A row of the F1 menu may have an older choice in the game's settings.ini, which counts as
# soon as this file says nothing of the row: its line is emptied then (`NAME=`: the default) and not taken out.
# VICTORY_MENU_* and VICTORY_PC_FSR go: for them an empty value is a choice of its own. Returns removed, emptied or
# missing.
function Remove-SettingChoice($Entries, [string]$Raw, [string]$Name) {
    if ($script:ManagedKeys.Contains($Name) -and $Name -notlike 'VICTORY_MENU_*' -and $Name -ne 'VICTORY_PC_FSR') {
        if (-not @($Entries | Where-Object { $_.Kind -eq 'setting' -and $_.Name -ieq $Name }).Count) { return 'missing' }
        [void](Set-SettingEntry $Entries $Name '')
        return 'emptied'
    }
    if (Remove-SettingEntry $Entries $Raw $Name) { return 'removed' }
    return 'missing'
}

# One typed or pasted line: Ok with Name/Value/Notes, or not Ok with Why. Forgiving where the meaning is clear (cmd's
# "set", PowerShell's "$env:", quotes, lower case), strict where it is not.
function ConvertFrom-SettingLine([string]$Line) {
    $l = "$Line".Trim(); $notes = @()
    if ($l -match '^set\s+(.+)$') { $l = $Matches[1].Trim(); $notes += "'set' taken off" }
    if ($l -match '^\$env:(.+)$') { $l = $Matches[1].Trim(); $notes += "'`$env:' taken off" }
    if ($l.Length -ge 2 -and $l.StartsWith('"') -and $l.EndsWith('"')) { $l = $l.Substring(1, $l.Length - 2).Trim() }
    $i = $l.IndexOf('=')
    if ($i -lt 0) { return @{ Ok = $false; Why = "no '=' in it: write NAME=value" } }
    $name = $l.Substring(0, $i).Trim(); $value = $l.Substring($i + 1).Trim()
    if (-not $name) { return @{ Ok = $false; Why = 'no name before the =' } }
    if ($name -notmatch '^[A-Za-z0-9_]+$') { return @{ Ok = $false; Why = 'the name may have only letters, digits and _ (no spaces)' } }
    if ($name -notmatch '^(?:VICTORY|XIAOHU)_[A-Z0-9_]+$') { return @{ Ok = $false; Why = 'the name must start with VICTORY_ or XIAOHU_' } }
    if ($name -cne $name.ToUpperInvariant()) { $name = $name.ToUpperInvariant(); $notes += 'name put in capitals' }
    if ($value.Length -ge 2 -and (($value.StartsWith('"') -and $value.EndsWith('"')) -or ($value.StartsWith("'") -and $value.EndsWith("'")))) {
        $value = $value.Substring(1, $value.Length - 2); $notes += 'quotes taken off (values go without quotes)'
    }
    return @{ Ok = $true; Name = $name; Value = $value; Notes = $notes }
}

# Pasted text: the good lines, the bad ones with why, and how many were skipped (empty, # comments).
function ConvertFrom-PastedLines([string]$Text) {
    $good = New-Object System.Collections.ArrayList; $bad = New-Object System.Collections.ArrayList; $skipped = 0; $n = 0
    foreach ($raw in ("$Text" -split "`r?`n")) {
        $n++
        $l = $raw.Trim()
        if (-not $l) { continue }
        if ($l.StartsWith('#') -or $l.StartsWith(';') -or $l -match '^rem(\s|$)') { $skipped++; continue }
        $r = ConvertFrom-SettingLine $l
        if ($r.Ok) { [void]$good.Add(@{ Line = $n; Name = $r.Name; Value = $r.Value; Notes = $r.Notes }) }
        else { [void]$bad.Add(@{ Line = $n; Text = $l; Why = $r.Why }) }
    }
    return @{ Good = $good; Bad = $bad; Skipped = $skipped }
}

# A line of victory-settings.txt that is the player's own work and no choice between settings: what the controller's buttons
# do, its sticks, dead zones and vibration (XIAOHU_PAD_*), and a folder or file named by hand, such as XIAOHU_DATA_DIR (where
# the saves lie) and XIAOHU_CONTROLS_INI (the keyboard's keys). Not the switches whose names end alike (XIAOHU_STABLE_PATH=1).
function Test-OwnSettingLine([string]$Name, [string]$Value) {
    # Of the controller an empty line too: it says that the button or stick is back at its default, over a choice settings.ini
    # still has. Without the line that choice counts again.
    if ($Name -match '^(?:XIAOHU|VICTORY)_PAD_') { return $true }
    $v = $Value.Trim().Trim('"').Trim()
    if (-not $v) { return $false }
    if ($v -match '^(?:0|1|on|off|true|false|yes|no|auto|default)$') { return $false }
    return $Name -match '^(?:XIAOHU|VICTORY)_(?:MNK_BINDINGS|SAVE_BACKUPS|(?:.+_)?(?:DIR|PATH|INI|FILE|HOME|CONFIG|DLL|RUNTIME))$'
}

# What Reset leaves in victory-settings.txt: those lines, each as it counts (the last of its name), and the comments.
# Where this folder has no such file the game takes an old one ($OldFile). Of that only the controller and the folder of the
# compiled pipelines count: the launcher itself names the folders of the saves, the cache and the keys, and taking an old
# line for them over would send the player to other saves.
function Get-OwnSettingLines([string]$Path, [string]$OldFile = '') {
    $here = Test-Path -LiteralPath $Path -PathType Leaf
    $from = if ($here) { $Path } else { $OldFile }
    if (-not $from) { return @() }
    $entries = Read-SettingsFile $from
    $last = @{}
    for ($i = 0; $i -lt $entries.Count; $i++) { if ($entries[$i].Kind -eq 'setting') { $last[$entries[$i].Name.ToUpperInvariant()] = $i } }
    $keep = @()
    for ($i = 0; $i -lt $entries.Count; $i++) {
        $e = $entries[$i]
        if ($e.Kind -ne 'setting') {
            if ($here -and $e.Raw -match '^\s*[#;]' -and -not (Test-SettingsHeaderLine $e.Raw)) { $keep += $e.Raw }
            continue
        }
        if ($last[$e.Name.ToUpperInvariant()] -ne $i -or -not (Test-OwnSettingLine $e.Name $e.Value)) { continue }
        if ($here -or $e.Name -match '_(?:PAD_.+|PIPELINE_CACHE_DIR)$') { $keep += $e.Raw }
    }
    return $keep
}

# The words of Reset where no locales\*.json can be read (left out by a virus scanner): those of locales\en.json.
$ResetEnglish = @{
    title = 'Reset to defaults'
    ask = 'Back to the defaults?'
    about = 'Every choice goes back to its default: the lines here, and what was chosen in the F1 menu (the game keeps that in settings.ini beside the saves). What you made yourself stays: controller buttons, sticks, dead zones and vibration, keyboard keys, your own folders, comments and your saves. The mode on the Play page stays too. Both files are copied first, with the date in the name.'
}

# The victory-settings.txt the game takes where the launcher's folder has none (home_dir in crates\xiaohu-core\src\config.rs).
function Get-OldSettingsFile {
    foreach ($d in $env:XIAOHU_HOME, $env:VICTORY_HOME, $(if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'victory' })) {
        $d = "$d".Trim().Trim('"').Trim()
        if ($d) { return (Join-Path $d $SettingsName) }
    }
    return ''
}

# The game's own settings.ini with every choice at its default. The F1 menu keeps its choices there too, and they count in
# every version's folder. Kept as they are, in whatever section: what the player made by hand (the controller's buttons,
# bind_*, and its sticks, dead zones and vibration, pad_*), the layer's own keys (where the pipeline cache lies, worker
# threads) and every comment. The title's own options say `default`, as the game writes them; the rows of [xiaohu] go, as in
# a file that never had them (not every one of them knows the word), and so do the values the Performance preset would
# bring back.
function ConvertTo-DefaultGameIni([string]$Text) {
    $own = '^(?:bind_.+|pad_.+|pipeline_cache_dir|keep_graphics_pipelines|preload_threads)$'
    $section = ''
    $out = New-Object System.Collections.Generic.List[string]
    foreach ($raw in ($Text -split "`n")) {
        $line = $raw.TrimEnd("`r")
        if ($line -match '^\s*\[([^\]]+)\]') { $section = $Matches[1].Trim().ToLowerInvariant() }
        elseif ($section -ne 'controller' -and $line -match '^\s*([^=;#\[\s][^=]*?)\s*=(.*)$') {
            $key = $Matches[1]; $value = $Matches[2].Trim()
            if ($key -notmatch $own) {
                if ($section -eq 'xiaohu' -or $key -like 'performance_preset_backup*' -or $key -eq 'load_tip') { continue }
                $at = if ($value.StartsWith('"')) { -1 } else { $value.IndexOfAny([char[]]';#') }
                $line = "$key = default$(if ($at -ge 0) { " $($value.Substring($at))" })"
            }
        }
        $out.Add($line)
    }
    return ($out -join "`r`n")
}

# The settings.ini of the game under $DataDir, one in each title's folder.
function Get-GameIniFiles([string]$DataDir) {
    if (-not $DataDir -or -not (Test-Path -LiteralPath $DataDir -PathType Container)) { return @() }
    return @(Get-ChildItem -LiteralPath $DataDir -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '^[0-9A-Fa-f]{8}$' } |
        ForEach-Object { Join-Path $_.FullName 'settings.ini' } | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf })
}

# Back to the defaults, with a dated copy beside each file first (git ignores those of victory-settings.txt):
# - the game's settings.ini under $DataDir (Get-GameDataDir; '' leaves it out): ConvertTo-DefaultGameIni;
# - victory-settings.txt: its first comment line and Get-OwnSettingLines. The file stays, also where there was none: without
#   one in this folder the game takes an old one ($OldFile). No other `NAME=` lines either: an empty VICTORY_MENU_FRAMEGEN= would
#   switch frame generation off, an empty VICTORY_PC_FSR= takes FSR away.
# Returns the copies made: Settings ('' when there was no file) and Ini. Nothing is changed when a copy fails.
function Reset-SettingsFile([string]$Path, [string]$DataDir = '', [string]$OldFile = '') {
    if ($script:ReadOnlyMode) { throw 'refusing to reset settings file in read-only snapshot mode' }
    if ([IO.Path]::GetFileName($Path) -cne $SettingsName) { throw "refusing to write '$Path': the settings file is named $SettingsName" }
    $own = @(Get-OwnSettingLines $Path $OldFile)
    $stamp = '{0:yyyyMMdd-HHmmss}' -f (Get-Date)
    $copy = {
        param([string]$From, [string]$To)
        Copy-Item -LiteralPath $From -Destination $To -Force
        if ((Get-FileHash -LiteralPath $To).Hash -ne (Get-FileHash -LiteralPath $From).Hash) { throw "the backup copy of $([IO.Path]::GetFileName($From)) does not match: nothing changed" }
        $To
    }
    $done = @{ Settings = ''; Ini = @() }
    $inis = @(Get-GameIniFiles $DataDir)
    foreach ($ini in $inis) { $done.Ini += (& $copy $ini (Join-Path ([IO.Path]::GetDirectoryName($ini)) "settings.backup-$stamp.ini")) }
    if (Test-Path -LiteralPath $Path -PathType Leaf) {
        $done.Settings = & $copy $Path (Join-Path ([IO.Path]::GetDirectoryName($Path)) "victory-settings.backup-$stamp.txt")
    }
    foreach ($ini in $inis) { Write-AtomicUtf8File $ini (ConvertTo-DefaultGameIni (Read-VictorySettingsText $ini)) }
    Write-AtomicUtf8File $Path (((@($DefaultSettingsHeader) + $own) -join "`r`n") + "`r`n")
    return $done
}

# Settings files the game never reads: the names Windows' hidden extensions and Notepad make, or the right name in the
# scripts folder.
function Find-StraySettings([string]$Dir) {
    $names = @('victory-settings.txt.txt', 'victory-settings', 'victory-settings.txt.ini', 'victory-settings.ini', 'victory_settings.txt',
        'victory-setting.txt', 'victory settings.txt', 'victory-settings (1).txt', 'victorysettings.txt')
    $found = @()
    foreach ($n in $names) { $p = Join-Path $Dir $n; if (Test-Path -LiteralPath $p -PathType Leaf) { $found += $p } }
    $inScripts = Join-Path (Join-Path $Dir 'scripts') $SettingsName
    if (Test-Path -LiteralPath $inScripts -PathType Leaf) { $found += $inScripts }
    return $found
}

# Their setting lines put over the right file; each stray renamed <name>.merged-<time> so it is not taken twice.
function Merge-StraySettings([string]$Dir, [string[]]$Paths) {
    if ($script:ReadOnlyMode) { throw 'refusing to merge stray settings in read-only snapshot mode' }
    $target = Join-Path $Dir $SettingsName
    $entries = Read-SettingsFile $target
    $n = 0
    foreach ($p in $Paths) {
        foreach ($e in (Read-SettingsFile $p)) {
            if ($e.Kind -eq 'setting') { [void](Set-SettingEntry $entries $e.Name $e.Value); $n++ }
        }
    }
    Write-SettingsFile $target $entries
    foreach ($p in $Paths) { Rename-Item -LiteralPath $p -NewName ('{0}.merged-{1:yyyyMMdd-HHmmss}' -f [IO.Path]::GetFileName($p), (Get-Date)) }
    return $n
}

# launcher.ini: this window's own choices (mode=N), never read by the game.
function Read-LauncherIni([string]$Dir) {
    $h = @{}
    try {
        $p = Join-Path $Dir $IniName
        if (Test-Path -LiteralPath $p) {
            foreach ($l in [IO.File]::ReadAllLines($p)) { if ($l -match '^\s*([A-Za-z0-9_]+)\s*=(.*)$') { $h[$Matches[1].ToLowerInvariant()] = $Matches[2].Trim() } }
        }
    } catch { }
    return $h
}
function Write-LauncherIni([string]$Dir, [hashtable]$H) {
    if ($script:ReadOnlyMode) { throw 'refusing to write launcher.ini in read-only snapshot mode' }
    $lines = @("# Xiaohu-Launcher.cmd's own choices. The game does not read this file; victory-settings.txt is the game's.")
    foreach ($k in ($H.Keys | Sort-Object)) { $lines += "$k=$($H[$k])" }
    Write-AtomicUtf8File (Join-Path $Dir $IniName) (($lines -join "`r`n") + "`r`n")
}

$DriverNoticeIniKey = 'driver_notice_dismissed_version'
function Test-DriverNoticeDismissed([hashtable]$Ini, [string]$DriverVersion) {
    if (-not $Ini -or -not $DriverVersion) { return $false }
    return $Ini.ContainsKey($DriverNoticeIniKey) -and ("$($Ini[$DriverNoticeIniKey])".Trim() -eq $DriverVersion.Trim())
}
function Set-DriverNoticeDismissed([string]$Dir, [string]$DriverVersion, [bool]$Dismiss) {
    $h = Read-LauncherIni $Dir
    if ($Dismiss -and $DriverVersion) {
        $h[$DriverNoticeIniKey] = $DriverVersion.Trim()
    } else {
        if ($h.ContainsKey($DriverNoticeIniKey)) { $h.Remove($DriverNoticeIniKey) }
    }
    Write-LauncherIni $Dir $h
    return $h
}

$RenderScaleIniKey = 'render_scale'
$RenderScales = @(
    @{ Id = 'medium'; Label = 'Medium'; Scale = '0.58'; Sub = '0.58 (a little over half each way)'; Tag = 'RECOMMENDED' }
    @{ Id = 'high';   Label = 'High';   Scale = '0.75'; Sub = '0.75 (sharper picture)'; Tag = '' }
)
function Resolve-RenderScale([string]$Raw) {
    $t = "$Raw".Trim().ToLowerInvariant()
    if ($t -eq 'high') { return 'high' }
    return 'medium'
}
function Get-RenderScaleInfo([string]$Choice) {
    $id = Resolve-RenderScale $Choice
    return ($RenderScales | Where-Object { $_.Id -eq $id } | Select-Object -First 1)
}
function Get-RenderScaleValue([string]$Choice) {
    return (Get-RenderScaleInfo $Choice).Scale
}
function Get-SavedRenderScale([string]$Dir) {
    $ini = Read-LauncherIni $Dir
    return (Resolve-RenderScale ([string]$ini[$RenderScaleIniKey]))
}
function Set-SavedRenderScale([string]$Dir, [string]$Choice) {
    $id = Resolve-RenderScale $Choice
    $h = Read-LauncherIni $Dir
    $h[$RenderScaleIniKey] = $id
    Write-LauncherIni $Dir $h
    return $h
}

$FlipCoverIniKey = 'flip_cover'
function Resolve-FlipCover([string]$Raw) {
    if (Get-Command Resolve-FlipCoverChoice -ErrorAction SilentlyContinue) {
        return $(if (Resolve-FlipCoverChoice $Raw) { 'on' } else { 'off' })
    }
    $t = "$Raw".Trim().ToLowerInvariant()
    if ($t -in @('0', 'off', 'false', 'no')) { return 'off' }
    return 'on'
}
function Get-SavedFlipCover([string]$Dir) {
    $ini = Read-LauncherIni $Dir
    return (Resolve-FlipCover ([string]$ini[$FlipCoverIniKey]))
}
function Set-SavedFlipCover([string]$Dir, [string]$Choice) {
    $val = Resolve-FlipCover $Choice
    $h = Read-LauncherIni $Dir
    $h[$FlipCoverIniKey] = $val
    Write-LauncherIni $Dir $h
    return $h
}

$PipeLruCapIniKey = 'pipeline_lru_cap'
function Resolve-PipelineLruCap([string]$Raw) {
    $t = "$Raw".Trim().ToLowerInvariant()
    if ($t -in @('1', 'on', 'true', 'yes')) { return 'on' }
    return 'off'
}
function Get-SavedPipelineLruCap([string]$Dir) {
    $ini = Read-LauncherIni $Dir
    return (Resolve-PipelineLruCap ([string]$ini[$PipeLruCapIniKey]))
}
function Set-SavedPipelineLruCap([string]$Dir, [string]$Choice) {
    $val = Resolve-PipelineLruCap $Choice
    $h = Read-LauncherIni $Dir
    $h[$PipeLruCapIniKey] = $val
    Write-LauncherIni $Dir $h
    return $h
}

$CloseWhilePlayingIniKey = 'close_while_playing'
function Resolve-CloseWhilePlaying([string]$Raw) {
    $t = "$Raw".Trim().ToLowerInvariant()
    if ($t -in @('0', 'off', 'false', 'no')) { return $false }
    return $true
}
function Get-SavedCloseWhilePlaying([string]$Dir) {
    $ini = Read-LauncherIni $Dir
    return (Resolve-CloseWhilePlaying ([string]$ini[$CloseWhilePlayingIniKey]))
}
function Set-SavedCloseWhilePlaying([string]$Dir, [bool]$Enabled) {
    $h = Read-LauncherIni $Dir
    $h[$CloseWhilePlayingIniKey] = if ($Enabled) { '1' } else { '0' }
    Write-LauncherIni $Dir $h
    return $h
}

# Loads a WPF ImageSource for Window.Icon from a .ico file without holding a file lock; returns $null silently if missing or unreadable.
function Get-LauncherIconSource([string]$IconPath) {
    if (-not $IconPath) { return $null }
    try {
        if (-not (Test-Path -LiteralPath $IconPath -PathType Leaf)) { return $null }
        $bytes = [IO.File]::ReadAllBytes($IconPath)
        if (-not $bytes -or $bytes.Length -lt 22) { return $null }
        $ms = New-Object IO.MemoryStream (, $bytes)
        try {
            $dec = New-Object Windows.Media.Imaging.IconBitmapDecoder(
                $ms,
                [Windows.Media.Imaging.BitmapCreateOptions]::None,
                [Windows.Media.Imaging.BitmapCacheOption]::OnLoad
            )
            if ($dec.Frames -and $dec.Frames.Count -gt 0) {
                $best = $dec.Frames | Sort-Object PixelWidth -Descending | Select-Object -First 1
                if ($best.CanFreeze) { $best.Freeze() }
                return $best
            }
        } finally {
            $ms.Dispose()
        }
    } catch { }
    return $null
}

# Returns $true if at least one running game process already has a created top-level window (MainWindowHandle != 0).
function Test-GameWindowReady($GameProcesses) {
    foreach ($gp in @($GameProcesses)) {
        if ($null -eq $gp) { continue }
        try {
            if ($gp.PSObject.Properties['MainWindowHandle']) {
                $mh = $gp.MainWindowHandle
                if ($mh -is [IntPtr]) {
                    if ($mh -ne [IntPtr]::Zero) { return $true }
                } elseif ([int64]$mh -ne 0) {
                    return $true
                }
            }
            $procId = 0
            if ($gp.PSObject.Properties['ProcessId']) { $procId = [int]$gp.ProcessId }
            elseif ($gp.PSObject.Properties['Id']) { $procId = [int]$gp.Id }
            if ($procId -gt 0) {
                $p = Get-Process -Id $procId -ErrorAction SilentlyContinue
                if ($p) {
                    try { $p.Refresh() } catch { }
                    if ($p.MainWindowHandle -ne [IntPtr]::Zero) { return $true }
                }
            }
        } catch { }
    }
    return $false
}

# Pure state transition for watching a launched game session (both CloseWhilePlaying ON and OFF paths).
function Resolve-GameWatchStep {
    param(
        [bool]$CloseWhilePlaying,
        [bool]$GameRunning,
        [bool]$GameWindowReady,
        [bool]$CmdAlive,
        [bool]$GameSeen,
        [double]$IdleSeconds = 0.0,
        [double]$RestartGraceSeconds = 25.0
    )
    if ($GameRunning) {
        if ($CloseWhilePlaying -and $GameWindowReady) {
            return @{
                Action     = 'close'
                GameSeen   = $true
                ResetIdle  = $true
                StatusKind = 'run'
                StatusText = 'Game running'
            }
        }
        return @{
            Action     = 'running'
            GameSeen   = $true
            ResetIdle  = $true
            StatusKind = 'run'
            StatusText = $(if ($CloseWhilePlaying) { 'Game starting (closing launcher once window opens)' } else { 'Game running' })
        }
    }
    if ($CmdAlive) {
        return @{
            Action     = $(if ($GameSeen) { 'waiting_cmd' } else { 'starting' })
            GameSeen   = $GameSeen
            ResetIdle  = $true
            StatusKind = 'warn'
            StatusText = $(if ($GameSeen) { 'Game ended: the console window is still open' } else { 'Starting (see the console window)' })
        }
    }
    $grace = if ($GameSeen) { $RestartGraceSeconds } else { 0.0 }
    if ($IdleSeconds -lt $grace) {
        return @{
            Action     = 'grace'
            GameSeen   = $GameSeen
            ResetIdle  = $false
            StatusKind = 'warn'
            StatusText = 'Waiting (an F1 restart starts the game again)'
        }
    }
    return @{
        Action     = 'restore'
        GameSeen   = $GameSeen
        ResetIdle  = $false
        StatusKind = 'none'
        StatusText = 'Game not running'
    }
}

function Format-ExitCodeText([int]$Code) {
    if ($Code -lt 0) {
        $u32 = [uint32]([BitConverter]::ToUInt32([BitConverter]::GetBytes($Code), 0))
        return ("$Code (0x{0:X8})" -f $u32)
    }
    return "$Code"
}

function Read-LogTailLines([string]$LogPath, [int]$MaxBytes = 262144) {
    if (-not $LogPath -or -not (Test-Path -LiteralPath $LogPath -PathType Leaf)) { return @() }
    $fs = $null; $rd = $null
    try {
        $fs = New-Object IO.FileStream($LogPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
        if ($fs.Length -gt $MaxBytes) {
            [void]$fs.Seek(-$MaxBytes, [IO.SeekOrigin]::End)
        }
        $rd = New-Object IO.StreamReader($fs, [Text.Encoding]::UTF8)
        $text = $rd.ReadToEnd()
        if (-not $text) { return @() }
        return @($text -split "`r?`n")
    } catch {
        return @()
    } finally {
        if ($null -ne $rd) { $rd.Dispose() } elseif ($null -ne $fs) { $fs.Dispose() }
    }
}

function Read-LastRunFpsFromLines([string[]]$Lines) {
    if (-not $Lines -or $Lines.Count -eq 0) { return @{ HostFps = $null; ShownFps = $null; Text = '' } }
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $hostSamples = New-Object System.Collections.Generic.List[double]
    $shownSamples = New-Object System.Collections.Generic.List[double]
    foreach ($l in $Lines) {
        if (-not $l) { continue }
        if ($l -match '(?:xiaohu|victory)_gpu::host:\s+(\d+(?:\.\d+)?)\s+fps,\s+\d+(?:\.\d+)?\s+ms/frame') {
            $v = [double]0
            if ([double]::TryParse($Matches[1], [Globalization.NumberStyles]::Float, $inv, [ref]$v) -and $v -gt 0.5 -and $v -lt 1000.0) {
                $hostSamples.Add($v)
            }
        } elseif ($l -match 'frame generation [^:]+:\s+per second\s+[\d.]+\s+frames generated by DLSS and\s+[\d.]+\s+by FSR,\s+(\d+(?:\.\d+)?)\s+presented by it,\s+(\d+(?:\.\d+)?)\s+of the title''s frames') {
            $fgPres = [double]0; $titleFps = [double]0
            if ([double]::TryParse($Matches[1], [Globalization.NumberStyles]::Float, $inv, [ref]$fgPres) -and
                [double]::TryParse($Matches[2], [Globalization.NumberStyles]::Float, $inv, [ref]$titleFps) -and
                $fgPres -gt 0.5 -and $titleFps -gt 0.5) {
                $shownSamples.Add($fgPres + $titleFps)
            }
        }
    }
    $med = {
        param($list)
        if (-not $list -or $list.Count -eq 0) { return $null }
        $arr = @($list | Sort-Object)
        $mid = [int]([Math]::Floor($arr.Count / 2))
        if (($arr.Count % 2) -eq 1) { return [double]$arr[$mid] }
        return ([double]$arr[$mid - 1] + [double]$arr[$mid]) / 2.0
    }
    $hFps = & $med $hostSamples
    $sFps = & $med $shownSamples
    $pick = if ($null -ne $sFps) { $sFps } elseif ($null -ne $hFps) { $hFps } else { $null }
    $txt = if ($null -ne $pick) {
        $num = [Math]::Round($pick, 1).ToString('0.0', $inv)
        if ($null -ne $sFps) { "$num fps (FG)" } else { "$num fps" }
    } else { '' }
    return @{ HostFps = $hFps; ShownFps = $sFps; Fps = $pick; Text = $txt }
}

function Read-LastRunSummary {
    param(
        [string]$LocalAppData = '',
        [switch]$CheckEnvLog,
        [string]$ExplicitLogPath = ''
    )
    $dirs = New-Object System.Collections.Generic.List[string]
    if (-not $ExplicitLogPath) {
        $rawDirs = if (Get-Command Get-XiaohuLogSearchDirs -ErrorAction SilentlyContinue) {
            @(Get-XiaohuLogSearchDirs $LocalAppData ([bool]$CheckEnvLog))
        } else {
            $d0 = @()
            if ($LocalAppData) {
                $d0 += (Join-Path $LocalAppData 'victory\logs')
                $d0 += (Join-Path $LocalAppData 'xiaohu\logs')
            }
            if ($CheckEnvLog) {
                if ($env:VICTORY_HOME) { $d0 += (Join-Path $env:VICTORY_HOME 'logs') }
                if ($env:XIAOHU_HOME) { $d0 += (Join-Path $env:XIAOHU_HOME 'logs') }
            }
            @($d0 | Select-Object -Unique)
        }
        foreach ($d in $rawDirs) { if ($d) { $dirs.Add($d) } }
    }

    $lastRunRec = $null
    $lastRunFileItem = $null
    if (-not $ExplicitLogPath) {
        foreach ($d in $dirs) {
            $cand = Join-Path $d 'last-run.txt'
            try {
                if (Test-Path -LiteralPath $cand -PathType Leaf) {
                    $fi = Get-Item -LiteralPath $cand -ErrorAction SilentlyContinue
                    if ($fi -and ($null -eq $lastRunFileItem -or $fi.LastWriteTimeUtc -gt $lastRunFileItem.LastWriteTimeUtc)) {
                        $lastRunFileItem = $fi
                    }
                }
            } catch { }
        }
    }

    $logPath = if ($ExplicitLogPath) { $ExplicitLogPath } else { Find-LatestRunLog -LocalAppData $LocalAppData -CheckEnvLog:$CheckEnvLog }
    $logItem = if ($logPath -and (Test-Path -LiteralPath $logPath -PathType Leaf)) { Get-Item -LiteralPath $logPath -ErrorAction SilentlyContinue } else { $null }

    if ($lastRunFileItem) {
        $map = @{}
        try {
            foreach ($line in (Get-Content -LiteralPath $lastRunFileItem.FullName -Encoding UTF8 -ErrorAction Stop)) {
                if ($line -match '^\s*([A-Za-z0-9_]+)\s*=\s*(.*)\s*$') {
                    $map[$Matches[1].ToLowerInvariant()] = $Matches[2].Trim()
                }
            }
        } catch { }
        $useRecord = $map.ContainsKey('exit_code') -and ($map['exit_code'] -match '^-?\d+$')
        if ($useRecord -and $logItem) {
            # Prefer a newer run log if someone ran without play-foxhound.ps1 after last-run.txt was written.
            if ($logItem.LastWriteTimeUtc -gt $lastRunFileItem.LastWriteTimeUtc.AddSeconds(15)) {
                $useRecord = $false
            }
        }
        if ($useRecord) {
            $code = [int]$map['exit_code']
            $endedAt = $lastRunFileItem.LastWriteTime
            if ($map.ContainsKey('ended_utc')) {
                $dt = [DateTime]::MinValue
                if ([DateTime]::TryParse($map['ended_utc'], [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::RoundtripKind, [ref]$dt)) {
                    $endedAt = $dt.ToLocalTime()
                }
            }
            $logLeaf = if ($map.ContainsKey('log') -and $map['log']) { $map['log'] } elseif ($logItem) { $logItem.Name } else { '' }
            # The log the record names, not a newer one of something else.
            $ownLog = if ($map['log']) { Join-Path $lastRunFileItem.DirectoryName ([IO.Path]::GetFileName($map['log'])) } else { '' }
            if ($ownLog -and (Test-Path -LiteralPath $ownLog -PathType Leaf)) { $logItem = Get-Item -LiteralPath $ownLog }
            $fpsInfo = if ($logItem) { Read-LastRunFpsFromLines (Read-LogTailLines $logItem.FullName) } else { @{ HostFps = $null; ShownFps = $null; Fps = $null; Text = '' } }
            $kind = if ($code -eq 0) { 'ok' } else { 'crash' }
            $title = if ($code -eq 0) { 'Last run ended normally.' } else { "Last run crashed with code $(Format-ExitCodeText $code)." }
            $detail = if ($endedAt) { "Ended $($endedAt.ToString('g'))$(if ($logLeaf) { " ($logLeaf)" })." } else { '' }
            return @{
                HasRun   = $true
                Kind     = $kind
                ExitCode = $code
                Title    = $title
                Detail   = $detail
                LogName  = $logLeaf
                EndedAt  = $endedAt
                Fps      = $fpsInfo.Fps
                HostFps  = $fpsInfo.HostFps
                ShownFps = $fpsInfo.ShownFps
                FpsText  = $fpsInfo.Text
            }
        }
    }

    if (-not $logItem) { return $null }

    $lines = Read-LogTailLines $logItem.FullName
    $fpsInfo = Read-LastRunFpsFromLines $lines
    $exitCode = $null
    $crashCodeText = ''
    $sawCrash = $false
    $sawClean = $false
    foreach ($l in $lines) {
        if ($l -match '^# (?:victory|xiaohu) exit code: (-?\d+)$') {
            $exitCode = [int]$Matches[1]
        } elseif ($l -match '^host abort \(the process (?:exits with|ends with exit) code 3\b') {
            $sawCrash = $true
            if ($null -eq $exitCode) { $exitCode = 3 }
        } elseif ($l -match '^(?:VIctory|xiaohu|Xiaohu): (?:unhandled exception|host GPU failure)(.*)$') {
            $sawCrash = $true
            if ($Matches[1] -match '(0x[0-9A-Fa-f]{8})') { $crashCodeText = $Matches[1] }
        } elseif ($l -match 'clean exit|exited cleanly|title exited') {
            $sawClean = $true
        }
    }

    $endedAt = $logItem.LastWriteTime
    $detail = "Last log: $($logItem.Name) ($($endedAt.ToString('g')))."
    if ($null -ne $exitCode) {
        $kind = if ($exitCode -eq 0) { 'ok' } else { 'crash' }
        $title = if ($exitCode -eq 0) { 'Last run ended normally.' } else { "Last run crashed with code $(Format-ExitCodeText $exitCode)." }
        return @{ HasRun = $true; Kind = $kind; ExitCode = $exitCode; Title = $title; Detail = $detail; LogName = $logItem.Name; EndedAt = $endedAt; Fps = $fpsInfo.Fps; HostFps = $fpsInfo.HostFps; ShownFps = $fpsInfo.ShownFps; FpsText = $fpsInfo.Text }
    }
    if ($sawCrash) {
        $title = if ($crashCodeText) { "Last run crashed with code $crashCodeText." } else { 'Last run crashed.' }
        return @{ HasRun = $true; Kind = 'crash'; ExitCode = $null; Title = $title; Detail = $detail; LogName = $logItem.Name; EndedAt = $endedAt; Fps = $fpsInfo.Fps; HostFps = $fpsInfo.HostFps; ShownFps = $fpsInfo.ShownFps; FpsText = $fpsInfo.Text }
    }
    if ($sawClean) {
        return @{ HasRun = $true; Kind = 'ok'; ExitCode = 0; Title = 'Last run ended normally.'; Detail = $detail; LogName = $logItem.Name; EndedAt = $endedAt; Fps = $fpsInfo.Fps; HostFps = $fpsInfo.HostFps; ShownFps = $fpsInfo.ShownFps; FpsText = $fpsInfo.Text }
    }
    return @{ HasRun = $true; Kind = 'unknown'; ExitCode = $null; Title = 'Last run finished.'; Detail = $detail; LogName = $logItem.Name; EndedAt = $endedAt; Fps = $fpsInfo.Fps; HostFps = $fpsInfo.HostFps; ShownFps = $fpsInfo.ShownFps; FpsText = $fpsInfo.Text }
}

# ---- Modes and starting the game --------------------------------------------------------------------------------

# The modes of PLAY_FRAMEGEN.cmd (scripts\play-gta6-framegen.ps1 sets what each means) and PLAY_16GB.cmd.
$Modes = @(
    @{ Id = '1'; Num = '1'; Title = 'Series X 1440p + frame gen'; Sub = '2560x1440 output with frame generation 2x.'; Tag = '1440P'; Kind = '' }
    @{ Id = '2'; Num = '2'; Title = 'Series X 1440p (no frame gen)'; Sub = '2560x1440 output without frame generation.'; Tag = ''; Kind = '' }
    @{ Id = '9'; Num = '9'; Title = 'Series X 1080p + frame gen'; Sub = 'Series X detail at 1920x1080 output with frame generation 2x.'; Tag = '1080P'; Kind = '' }
    @{ Id = '3'; Num = '3'; Title = 'Series S 1080p + frame gen'; Sub = '1080p output with frame generation.'; Tag = ''; Kind = '' }
    @{ Id = '4'; Num = '4'; Title = 'Series X 1440p + frame gen (alt)'; Sub = 'Same as Mode 1 (uses Render scale above).'; Tag = ''; Kind = '' }
    @{ Id = '5'; Num = '5'; Title = 'EXTREME Series S 1080p'; Sub = '1080p + frame gen + uncapped FPS + big pools.'; Tag = 'EXTREME'; Kind = 'hot' }
    @{ Id = '6'; Num = '6'; Title = 'EXTREME Series X 1440p'; Sub = '1440p + frame gen + uncapped FPS + big pools.'; Tag = 'EXTREME'; Kind = 'hot' }
    @{ Id = '7'; Num = '7'; Title = 'LOW SPEC (8 GB cards)'; Sub = 'Series S 1080p + frame gen, less texture memory.'; Tag = 'LOW SPEC 8 GB'; Kind = '' }
    @{ Id = '16'; Num = '16'; Title = '16 GB RAM profile'; Sub = 'Series S 1080p, no frame gen, lower memory caps (PLAY_16GB.cmd).'; Tag = '16 GB RAM'; Kind = '' }
)
$ModeIds = @($Modes | ForEach-Object { $_.Id })

# Whether a mode starts with frame generation (2 and the 16 GB profile do not; the F1 menu can still change it).
function Test-ModeFrameGen([string]$Mode) { return $Mode -notin '2', '16' }

function Get-RecommendedMode([int64]$RamMB, [string]$GpuName, [int64]$CardMB, [int]$PhysicalCores) {
    if ($env:XIAOHU_AUTO_PROFILE -eq '1' -and (Get-Command Get-AutoProfileMode -ErrorAction SilentlyContinue)) {
        return Get-AutoProfileMode $RamMB $GpuName $CardMB $PhysicalCores
    }
    $limit = if ($ram16BelowMB -gt 0) { $ram16BelowMB } else { 20480 }
    if ($RamMB -gt 0 -and $RamMB -lt $limit) { return '16' }
    return '3'
}

# Why that mode: the first sentence beside it on This PC. $Ram: the memory in words. (Mode 9 is for cards of AMD's too.)
function Get-RecommendedWhy([string]$Mode, [string]$Ram) {
    switch ($Mode) {
        '16' { return "Windows sees $Ram of RAM. The 16 GB profile uses Series S, turns off frame generation and lowers memory caps." }
        '7' { return 'The low-spec profile reduces texture memory use.' }
        '9' { return 'This card has 16 GB class VRAM and the CPU has more than six physical cores.' }
    }
    return 'Mode 3 uses Series S 1080p with frame generation. Mode 1 offers Series X 1440p.'
}

function Test-SavedModeChoice([hashtable]$Ini) {
    # Some distributions shipped a launcher.ini with the default mode already filled in.
    ($ModeIds -contains $Ini['mode']) -and ($Ini['mode'] -ne '3' -or $Ini['mode_chosen'] -eq '1')
}

function Save-Mode([string]$Dir = $script:SettingsDir, [string]$Mode = $script:Mode, [bool]$FromUser = $script:ModeFromUser) {
    if (-not $FromUser) { return }
    try {
        $h = Read-LauncherIni $Dir
        $h['mode'] = $Mode
        $h['mode_chosen'] = '1'
        Write-LauncherIni $Dir $h
    } catch { Set-Status (Get-SaveFailureText $_ 'Could not save launcher.ini: ') }
}

# What PLAY (or Check setup / Preload Shaders) runs: the .cmd, its cmd.exe arguments, and the render scale / flip cover / pipeline cap env values.
function Get-PlayCommand([string]$Mode, [switch]$Check, [switch]$Preload, [string]$RenderScale = 'medium', [string]$FlipCover = 'on', [string]$PipelineLruCap = 'off', [bool]$PipelineLruCapEligible = $true) {
    $file = if ($Mode -eq '16' -and -not $Preload) { 'PLAY_16GB.cmd' } else { 'PLAY_FRAMEGEN.cmd' }
    $path = Join-Path $repo $file
    $arg = if ($Preload) { if ($Mode -eq '16') { 'preload 16' } else { "preload $Mode" } } elseif ($Check) { 'check' } elseif ($Mode -eq '16') { '' } else { $Mode }
    $inner = if ($arg) { "`"$path`" $arg" } else { "`"$path`"" }
    $rs = Resolve-RenderScale $RenderScale
    $rsVal = Get-RenderScaleValue $rs
    $fc = Resolve-FlipCover $FlipCover
    $pc = if ($PipelineLruCapEligible) { Resolve-PipelineLruCap $PipelineLruCap } else { 'off' }
    $envMap = @{ GTA6_RENDER_SCALE = $rsVal; XIAOHU_LAUNCHED_BY = 'xiaohu-launcher' }
    if ($fc -eq 'off') { $envMap['XIAOHU_FLIP_COVER'] = '0' }
    if ($pc -eq 'on') { $envMap['XIAOHU_PIPELINE_LRU_CAP'] = '2000' }
    return @{ File = $file; Path = $path; Arguments = "/c `"$inner`""; RenderScale = $rs; ScaleValue = $rsVal; FlipCover = $fc; PipelineLruCap = $pc; Env = $envMap }
}

# Whether the opt-in 6 GB card profile switch (XIAOHU_CARD6_PROFILE / VICTORY_CARD6_PROFILE) is enabled
# in the settings map or process environment. Default OFF; nothing changes unless explicitly opted in.
function Test-Card6ProfileInMap([hashtable]$Map) {
    $raw = ''
    if ($Map -and $Map.ContainsKey('XIAOHU_CARD6_PROFILE') -and "$($Map['XIAOHU_CARD6_PROFILE'])".Trim() -ne '') {
        $raw = [string]$Map['XIAOHU_CARD6_PROFILE']
    } elseif ($Map -and $Map.ContainsKey('VICTORY_CARD6_PROFILE') -and "$($Map['VICTORY_CARD6_PROFILE'])".Trim() -ne '') {
        $raw = [string]$Map['VICTORY_CARD6_PROFILE']
    } elseif ($env:XIAOHU_CARD6_PROFILE) {
        $raw = [string]$env:XIAOHU_CARD6_PROFILE
    } elseif ($env:VICTORY_CARD6_PROFILE) {
        $raw = [string]$env:VICTORY_CARD6_PROFILE
    }
    return ("$raw".Trim().ToLowerInvariant() -in @('1', 'on', 'true', 'yes'))
}

# Writes the opt-in 6 GB card profile bundle into $Entries while preserving all unrelated lines and comments.
function Apply-Card6ProfileToEntries($Entries, [string]$Header = '') {
    $bundle = if (Get-Command Get-Card6ProfileSettings -ErrorAction SilentlyContinue) {
        Get-Card6ProfileSettings
    } else {
        [ordered]@{
            XIAOHU_CARD6_PROFILE  = '1'
            VICTORY_MENU_CONSOLE  = 'series-s'
            VICTORY_HW_RT         = '0'
            VICTORY_MENU_FRAMEGEN = '0'
            XIAOHU_TEXTURE_DETAIL = '1'
            XIAOHU_STREAM_BUDGET  = '2500'
            VICTORY_MENU_DLSS     = 'performance'
        }
    }
    Ensure-SettingsHeader $Entries $Header
    foreach ($k in $bundle.Keys) {
        [void](Set-SettingEntry $Entries ([string]$k) ([string]$bundle[$k]))
    }
    return $bundle
}

# Reconciles launcher Play-page controls (Mode, RenderScale, FlipCover, PipelineLruCap) with victory-settings.txt
# before launching. Documented precedence rule:
#   1. Unknown / hand-added KEY=VALUE lines (e.g. XIAOHU_RT_COUNTERS=1, XIAOHU_STREAM_BUDGET=2200,
#      VICTORY_RAM16_PROFILE=1) and all comments / blank lines survive every save in original order.
#   2. For keys that both the player (by hand in victory-settings.txt) and a launcher Play-page
#      control govern (Flip Cover: XIAOHU_FLIP_COVER / VICTORY_FLIP_COVER; Render Scale:
#      XIAOHU_UPSCALER_SCALE / VICTORY_UPSCALER_SCALE / VICTORY_MENU_DLSS; Mode 16:
#      VICTORY_RAM16_PROFILE / XIAOHU_RAM16_PROFILE; Pipeline LRU cap:
#      XIAOHU_PIPELINE_LRU_CAP / VICTORY_PIPELINE_LRU_CAP), the player's line in victory-settings.txt
#      wins UNLESS the player changed that launcher control in this session.
#   3. When a control WAS changed in this session and a conflicting key is already present in
#      victory-settings.txt, only that owned key is updated in place (keeping every other line
#      and comment verbatim in order). When nothing needs updating, the file is not written.
function Resolve-LauncherPlayLaunch {
    param(
        [string]$SettingsPath = '',
        [string]$Mode = '3',
        [string]$RenderScale = 'medium',
        [string]$FlipCover = 'on',
        [string]$PipelineLruCap = 'off',
        [bool]$PipelineLruCapEligible = $true,
        [switch]$Check,
        [switch]$Preload,
        [bool]$ModeChangedInSession = $false,
        [bool]$RenderScaleChangedInSession = $false,
        [bool]$FlipCoverChangedInSession = $false,
        [bool]$PipelineLruCapChangedInSession = $false,
        [switch]$NoWrite
    )
    $cmd = Get-PlayCommand $Mode -Check:$Check -Preload:$Preload -RenderScale $RenderScale -FlipCover $FlipCover -PipelineLruCap $PipelineLruCap -PipelineLruCapEligible $PipelineLruCapEligible
    $envOut = @{}
    foreach ($ek in $cmd.Env.Keys) { $envOut[$ek] = $cmd.Env[$ek] }

    $entries = if ($SettingsPath) { Read-SettingsFile $SettingsPath } else { New-Object System.Collections.ArrayList }
    $map = Get-EntriesKeyMap $entries
    $dirty = $false

    # 1. Flip Cover (XIAOHU_FLIP_COVER / VICTORY_FLIP_COVER).
    $flipKeys = @('XIAOHU_FLIP_COVER', 'VICTORY_FLIP_COVER')
    $presentFlipKeys = @($flipKeys | Where-Object { $map.ContainsKey($_) -and "$($map[$_])".Trim() -ne '' })
    if ($presentFlipKeys.Count -gt 0) {
        if ($FlipCoverChangedInSession) {
            $fcVal = if ($cmd.FlipCover -eq 'off') { '0' } else { '1' }
            foreach ($fk in $presentFlipKeys) {
                [void](Set-SettingEntry $entries $fk $fcVal)
                $dirty = $true
            }
            if ($fcVal -eq '0') { $envOut['XIAOHU_FLIP_COVER'] = '0' }
            elseif ($envOut.ContainsKey('XIAOHU_FLIP_COVER')) { $envOut.Remove('XIAOHU_FLIP_COVER') }
        } else {
            # Player's hand-edited line wins when Flip Cover was not changed in this session.
            if ($envOut.ContainsKey('XIAOHU_FLIP_COVER')) { $envOut.Remove('XIAOHU_FLIP_COVER') }
        }
    }

    # 2. Render Scale (XIAOHU_UPSCALER_SCALE / VICTORY_UPSCALER_SCALE / VICTORY_MENU_DLSS).
    $scaleKeys = @('XIAOHU_UPSCALER_SCALE', 'VICTORY_UPSCALER_SCALE')
    $presentScaleKeys = @($scaleKeys | Where-Object { $map.ContainsKey($_) -and "$($map[$_])".Trim() -ne '' })
    $hasMenuDlss = $map.ContainsKey('VICTORY_MENU_DLSS') -and "$($map['VICTORY_MENU_DLSS'])".Trim() -ne ''
    if ($presentScaleKeys.Count -gt 0 -or $hasMenuDlss) {
        if ($RenderScaleChangedInSession) {
            foreach ($sk in $presentScaleKeys) {
                [void](Set-SettingEntry $entries $sk $cmd.ScaleValue)
                $dirty = $true
            }
            if ($hasMenuDlss) {
                $curDlss = "$($map['VICTORY_MENU_DLSS'])".Trim().ToLowerInvariant()
                if ($curDlss -notin @('off', '0')) {
                    $nextDlss = if ($cmd.RenderScale -eq 'high') { 'quality' } else { 'performance' }
                    [void](Set-SettingEntry $entries 'VICTORY_MENU_DLSS' $nextDlss)
                    $dirty = $true
                }
            }
        } else {
            # Player's hand-edited scale/DLSS line wins when Render Scale was not changed in this session.
            if ($envOut.ContainsKey('GTA6_RENDER_SCALE')) { $envOut.Remove('GTA6_RENDER_SCALE') }
        }
    }

    # 3. Mode 16 / RAM16 (VICTORY_RAM16_PROFILE / XIAOHU_RAM16_PROFILE).
    $ram16Keys = @('VICTORY_RAM16_PROFILE', 'XIAOHU_RAM16_PROFILE')
    $presentRam16Keys = @($ram16Keys | Where-Object { $map.ContainsKey($_) -and "$($map[$_])".Trim() -ne '' })
    if ($presentRam16Keys.Count -gt 0 -and $ModeChangedInSession) {
        $ramVal = if ($Mode -eq '16') { '1' } else { '0' }
        foreach ($rk in $presentRam16Keys) {
            [void](Set-SettingEntry $entries $rk $ramVal)
            $dirty = $true
        }
    }

    # 4. Pipeline LRU cap (XIAOHU_PIPELINE_LRU_CAP / VICTORY_PIPELINE_LRU_CAP).
    $pipeCapKeys = @('XIAOHU_PIPELINE_LRU_CAP', 'VICTORY_PIPELINE_LRU_CAP')
    $presentPipeCapKeys = @($pipeCapKeys | Where-Object { $map.ContainsKey($_) -and "$($map[$_])".Trim() -ne '' })
    if ($presentPipeCapKeys.Count -gt 0) {
        if ($PipelineLruCapChangedInSession) {
            $pcVal = if ($cmd.PipelineLruCap -eq 'on') { '2000' } else { '0' }
            foreach ($pk in $presentPipeCapKeys) {
                [void](Set-SettingEntry $entries $pk $pcVal)
                $dirty = $true
            }
            if ($pcVal -eq '2000') { $envOut['XIAOHU_PIPELINE_LRU_CAP'] = '2000' }
            elseif ($envOut.ContainsKey('XIAOHU_PIPELINE_LRU_CAP')) { $envOut.Remove('XIAOHU_PIPELINE_LRU_CAP') }
        } else {
            # Player's hand-added line wins when the checkbox was not changed in this session.
            if ($envOut.ContainsKey('XIAOHU_PIPELINE_LRU_CAP')) { $envOut.Remove('XIAOHU_PIPELINE_LRU_CAP') }
        }
    }

    # 5. Opt-in 6 GB card profile (XIAOHU_CARD6_PROFILE / VICTORY_CARD6_PROFILE; default OFF).
    # When off, nothing is added or changed. When opted in, supplies 6 GB safe defaults for keys
    # not explicitly overridden in victory-settings.txt.
    if (Test-Card6ProfileInMap $map) {
        $envOut['XIAOHU_CARD6_PROFILE'] = '1'
        $hasKey = { param([string[]]$Keys) foreach ($k in $Keys) { if ($map.ContainsKey($k) -and "$($map[$k])".Trim() -ne '') { return $true } }; return $false }
        if (-not (& $hasKey @('XIAOHU_CONSOLE', 'VICTORY_CONSOLE', 'VICTORY_MENU_CONSOLE'))) { $envOut['XIAOHU_CONSOLE'] = 'series-s' }
        if (-not (& $hasKey @('XIAOHU_HW_RT', 'VICTORY_HW_RT'))) { $envOut['XIAOHU_HW_RT'] = '0' }
        if (-not (& $hasKey @('XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION', 'VICTORY_MENU_FRAMEGEN', 'VICTORY_FRAMEGEN'))) { $envOut['XIAOHU_FRAME_GENERATION'] = 'off' }
        if (-not (& $hasKey @('XIAOHU_TEXTURE_DETAIL', 'VICTORY_TEXTURE_DETAIL'))) { $envOut['XIAOHU_TEXTURE_DETAIL'] = '1' }
        if (-not (& $hasKey @('XIAOHU_STREAM_BUDGET', 'VICTORY_STREAM_BUDGET'))) { $envOut['XIAOHU_STREAM_BUDGET'] = '2500' }
        if (-not (& $hasKey @('XIAOHU_UPSCALER_SCALE', 'VICTORY_UPSCALER_SCALE', 'VICTORY_MENU_DLSS'))) { $envOut['GTA6_RENDER_SCALE'] = '0.58' }
    }

    $wrote = $false
    if ($dirty -and -not $NoWrite -and -not $script:ReadOnlyMode -and $SettingsPath) {
        Write-SettingsFile $SettingsPath $entries
        $wrote = $true
    }
    return @{
        Command         = $cmd
        Env             = $envOut
        Dirty           = $dirty
        SettingsUpdated = $wrote
        FilePath        = $SettingsPath
    }
}

# PowerShell for the report: pwsh where there is one, as REPORT.cmd chooses (`where pwsh`).
function Get-ReportShell {
    $c = Get-Command pwsh -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($c) { return $c.Source }
    return 'powershell'
}

# ---- F1 settings mirror (schema from victory.exe, labels from locales\*.json) -----------------------------------

function Test-SettingsHeaderLine([string]$Line) {
    $t = "$Line".Trim()
    return ($t -eq $DefaultSettingsHeader) -or $t.StartsWith('# Saved by Xiaohu ') -or $t.StartsWith('# Saved by the F1 menu;')
}

# Ensures a single F1 settings header line is present while keeping all other comments and foreign lines in place.
function Ensure-SettingsHeader($Entries, [string]$Header = '') {
    $hdr = if ($Header) { $Header } else { $DefaultSettingsHeader }
    $firstHdr = -1
    for ($i = 0; $i -lt $Entries.Count; $i++) {
        if ($Entries[$i].Kind -eq 'text' -and (Test-SettingsHeaderLine $Entries[$i].Raw)) {
            if ($firstHdr -lt 0) {
                $firstHdr = $i
                $Entries[$i].Raw = $hdr
            }
        }
    }
    if ($firstHdr -lt 0) {
        $Entries.Insert(0, [pscustomobject]@{ Kind = 'text'; Name = ''; Value = ''; Raw = $hdr; Changed = $false })
    } else {
        for ($i = $Entries.Count - 1; $i -gt $firstHdr; $i--) {
            if ($Entries[$i].Kind -eq 'text' -and (Test-SettingsHeaderLine $Entries[$i].Raw)) {
                $Entries.RemoveAt($i)
            }
        }
    }
}

function Resolve-VictoryExePath([string]$RepoRoot, $ReadingsObj = $null) {
    if ($ReadingsObj -and $ReadingsObj.BuiltFullPath -and (Test-Path -LiteralPath $ReadingsObj.BuiltFullPath -PathType Leaf)) {
        return [string]$ReadingsObj.BuiltFullPath
    }
    foreach ($rel in @('target\release\victory.exe', 'target\release\xiaohu.exe', 'bin\victory.exe', 'bin\xiaohu.exe', 'target\debug\victory.exe')) {
        $cand = Join-Path $RepoRoot $rel
        if (Test-Path -LiteralPath $cand -PathType Leaf) { return $cand }
    }
    return ''
}

function ConvertFrom-F1SchemaJson([string]$JsonText) {
    if (-not $JsonText -or -not $JsonText.Trim()) { throw 'empty JSON response from settings-schema' }
    $obj = $JsonText | ConvertFrom-Json
    if ($null -eq $obj -or $null -eq $obj.pages -or $null -eq $obj.settings) {
        throw 'settings-schema JSON is missing required pages or settings fields'
    }
    return $obj
}

# Calls `victory.exe settings-schema` hidden (no console window) and parses its JSON definition.
function Get-F1SettingsSchema([string]$ExePath, [string]$WorkingDir) {
    if (-not $ExePath -or -not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
        return @{ Ok = $false; Schema = $null; Error = "victory.exe was not found yet (build or extract $($script:XiaohuBrand) first)." }
    }
    try {
        $psi = New-Object Diagnostics.ProcessStartInfo($ExePath, 'settings-schema')
        $psi.WorkingDirectory = $WorkingDir
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.StandardOutputEncoding = [Text.Encoding]::UTF8
        $p = [Diagnostics.Process]::Start($psi)
        $outTask = $p.StandardOutput.ReadToEndAsync()
        $errTask = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(10000)) {
            try { $p.Kill() } catch { }
            return @{ Ok = $false; Schema = $null; Error = 'victory.exe settings-schema timed out.' }
        }
        $stdout = $outTask.Result
        $stderr = $errTask.Result
        if ($p.ExitCode -ne 0) {
            $why = if ($stderr -and $stderr.Trim()) { $stderr.Trim() } else { "exit code $($p.ExitCode)" }
            return @{ Ok = $false; Schema = $null; Error = "victory.exe settings-schema failed ($why)." }
        }
        $schema = ConvertFrom-F1SchemaJson $stdout
        return @{ Ok = $true; Schema = $schema; Error = '' }
    } catch {
        return @{ Ok = $false; Schema = $null; Error = "Could not query victory.exe settings-schema: $($_.Exception.Message)" }
    }
}

$SupportedLocales = @('en', 'de', 'fr', 'pl', 'tr', 'zh-CN', 'zh-TW', 'es', 'pt-BR', 'ru', 'it')

function Resolve-LocaleTag([string]$Requested) {
    $t = "$Requested".Trim()
    if (-not $t -or $t -ieq 'auto' -or $t -ieq 'system' -or $t -ieq 'default') {
        try { $t = [Globalization.CultureInfo]::CurrentUICulture.Name } catch { $t = 'en' }
    }
    $norm = $t -replace '_', '-'
    foreach ($tag in $SupportedLocales) {
        if ($norm -ieq $tag) { return $tag }
    }
    $lc = $norm.ToLowerInvariant()
    if ($lc -like 'zh-tw*' -or $lc -like 'zh-hk*' -or $lc -like 'zh-hant*') { return 'zh-TW' }
    if ($lc -like 'zh*') { return 'zh-CN' }
    if ($lc -like 'pt*') { return 'pt-BR' }
    $base = ($lc -split '-')[0]
    foreach ($tag in $SupportedLocales) {
        if ($base -ieq $tag.ToLowerInvariant()) { return $tag }
    }
    return 'en'
}

# Loads locales\en.json as the base fallback, then overlays locales\<tag>.json if present.
function Read-LocaleCatalog([string]$RepoRoot, [string]$LangTag = '') {
    $cat = @{}
    $locDir = Join-Path $RepoRoot 'locales'
    $loadOne = {
        param([string]$Tag)
        $path = Join-Path $locDir "$Tag.json"
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return }
        try {
            $raw = [IO.File]::ReadAllText($path, [Text.Encoding]::UTF8)
            $json = $raw | ConvertFrom-Json
            if ($json -and $json.messages) {
                foreach ($prop in $json.messages.PSObject.Properties) {
                    $cat[$prop.Name] = [string]$prop.Value
                }
            }
        } catch { }
    }
    & $loadOne 'en'
    $resolved = Resolve-LocaleTag $LangTag
    if ($resolved -ine 'en') { & $loadOne $resolved }
    return @{ Tag = $resolved; Messages = $cat }
}

function Expand-VersionTokens([string]$Text) {
    if (-not $Text -or $Text.IndexOf('{version}') -lt 0) { return $Text }
    if ($script:XiaohuVersion) { return $Text.Replace('{version}', $script:XiaohuVersion) }
    return $Text.Replace(' v{version}', '').Replace('v{version}', '').Replace('{version}', '')
}

function Resolve-LocaleText([hashtable]$Messages, [string]$Key, [string]$Fallback) {
    if ($Key -and $Messages -and $Messages.ContainsKey($Key) -and $Messages[$Key]) {
        return (Expand-VersionTokens ([string]$Messages[$Key]))
    }
    return (Expand-VersionTokens $Fallback)
}

# Mirrors Rust `settings::title_case_choice` so choice texts read identically to the F1 menu.
function Format-TitleCaseChoice([string]$Text) {
    if (-not $Text) { return '' }
    switch -Exact ($Text) {
        'dlss'   { return 'DLSS' }
        'dlaa'   { return 'DLAA' }
        'native' { return 'Native / DLAA' }
        'fsr'    { return 'FSR' }
        'xess'   { return 'XeSS' }
        'mvfg'   { return 'MVFG' }
        '2x'     { return '2X' }
        '3x'     { return '3X' }
        '4x'     { return '4X' }
        '5x'     { return '5X' }
        '6x'     { return '6X' }
    }
    $sb = New-Object Text.StringBuilder $Text.Length
    $capNext = $true
    $inv = [Globalization.CultureInfo]::InvariantCulture
    foreach ($ch in $Text.ToCharArray()) {
        if ($capNext -and [char]::IsLower($ch)) {
            [void]$sb.Append([char]::ToUpper($ch, $inv))
            $capNext = $false
        } else {
            [void]$sb.Append($ch)
            $capNext = ($ch -eq ' ' -or $ch -eq '/' -or $ch -eq '(')
        }
    }
    return $sb.ToString()
}

function Format-F1ChoiceLabel([hashtable]$Messages, $ValSpec) {
    $lk = if ($ValSpec.label_key) { [string]$ValSpec.label_key } else { '' }
    $dk = if ($ValSpec.label_detail_key) { [string]$ValSpec.label_detail_key } else { '' }
    $df = if ($ValSpec.label_detail_fallback) { [string]$ValSpec.label_detail_fallback } else { '' }
    if ($lk -eq 'menu.value.default' -and ($dk -or $df)) {
        $defWord = Format-TitleCaseChoice (Resolve-LocaleText $Messages 'menu.value.default' 'default')
        $detail = if ($dk) {
            $rawD = Resolve-LocaleText $Messages $dk $df
            Format-TitleCaseChoice $rawD
        } else {
            $df
        }
        return "$defWord ($detail)"
    }
    if ($lk -like 'pad_bind.*') {
        # What a controller's button does: names of buttons and keys, written as they are.
        return (Resolve-LocaleText $Messages $lk ([string]$ValSpec.label_fallback)).Replace('{0}', $df)
    }
    if ($lk) {
        $raw = Resolve-LocaleText $Messages $lk ([string]$ValSpec.label_fallback)
        if ($lk -in @('look.display.automatic', 'look.display.windowed', 'look.display.borderless')) {
            return $raw
        }
        return Format-TitleCaseChoice $raw
    }
    return [string]$ValSpec.label_fallback
}

function Get-EntriesKeyMap($Entries) {
    $map = New-Object 'System.Collections.Generic.Dictionary[string,string]' ([StringComparer]::OrdinalIgnoreCase)
    foreach ($e in $Entries) {
        if ($e.Kind -eq 'setting') {
            $map[$e.Name] = $e.Value
        }
    }
    return $map
}

function Find-MatchingChoiceId($SettingSpec, [string]$RawValue) {
    $t = "$RawValue".Trim()
    foreach ($v in $SettingSpec.values) {
        if ($v.id -ieq $t) { return [string]$v.id }
        if ($v.value -ne '' -and $v.value -ieq $t) { return [string]$v.id }
        if ($v.value -eq '' -and $t -eq '') { return [string]$v.id }
        if ($v.aliases) {
            foreach ($a in $v.aliases) {
                if ("$a" -ieq $t) { return [string]$v.id }
            }
        }
    }
    return $null
}

# Resolves a setting's current choice from victory-settings.txt (with a one-time fallback to legacy launcher.ini).
function Get-F1SettingCurrentValue($SettingSpec, $KeyMap, [hashtable]$LegacyIni = @{}) {
    $primary = [string]$SettingSpec.key
    $primarySetNonEmpty = $KeyMap.ContainsKey($primary) -and "$($KeyMap[$primary])".Trim() -ne ''

    # 1. Explicit non-empty value in read_keys (in schema priority order).
    $anyReadKeyPresent = $false
    foreach ($rk in @($SettingSpec.read_keys)) {
        if ($KeyMap.ContainsKey([string]$rk)) {
            $anyReadKeyPresent = $true
            $val = "$($KeyMap[[string]$rk])".Trim()
            if ($val -ne '') {
                $matched = Find-MatchingChoiceId $SettingSpec $val
                if ($null -ne $matched) {
                    return @{ ValueId = $matched; FromLegacyIni = $false; LegacyKey = '' }
                }
            }
        }
    }

    # 2. Companion match_when rules (e.g. upscaler: VICTORY_PC_FSR=1 -> fsr, VICTORY_MENU_DLSS=off -> off).
    if (-not $primarySetNonEmpty) {
        foreach ($v in $SettingSpec.values) {
            if ($v.PSObject.Properties['match_when'] -and $v.match_when) {
                foreach ($rule in $v.match_when) {
                    $rk = [string]$rule.key
                    if ($KeyMap.ContainsKey($rk)) {
                        $cur = "$($KeyMap[$rk])".Trim()
                        foreach ($cand in @($rule.values)) {
                            if ($cur -ieq [string]$cand) {
                                return @{ ValueId = [string]$v.id; FromLegacyIni = $false; LegacyKey = '' }
                            }
                        }
                    }
                }
            }
        }
    }

    # 3. Primary key explicitly present as empty (`KEY=`): match default/empty choice.
    if ($anyReadKeyPresent) {
        $matchedEmpty = Find-MatchingChoiceId $SettingSpec ''
        if ($null -ne $matchedEmpty) {
            return @{ ValueId = $matchedEmpty; FromLegacyIni = $false; LegacyKey = '' }
        }
        return @{ ValueId = [string]$SettingSpec.default; FromLegacyIni = $false; LegacyKey = '' }
    }

    # 4. One-time fallback to legacy launcher.ini if an older launcher stored a copy there.
    if ($LegacyIni -and $LegacyIni.Count -gt 0) {
        $candidates = @([string]$SettingSpec.id) + @($SettingSpec.read_keys)
        foreach ($ck in $candidates) {
            $lk = "$ck".ToLowerInvariant()
            if ($lk -eq 'mode') { continue }
            if ($LegacyIni.ContainsKey($lk)) {
                $raw = "$($LegacyIni[$lk])".Trim()
                $matched = Find-MatchingChoiceId $SettingSpec $raw
                if ($null -ne $matched) {
                    return @{ ValueId = $matched; FromLegacyIni = $true; LegacyKey = $lk }
                }
            }
        }
    }

    return @{ ValueId = [string]$SettingSpec.default; FromLegacyIni = $false; LegacyKey = '' }
}

# All vendors: frame generation needs a layer upscaler (DLSS, FSR, or XeSS) for
# depth and motion-vector inputs; returns a clear hint when Upscaler is Off and
# Frame Generation is enabled, or '' otherwise.
function Get-FgNeedsUpscalerHint([string]$UpscalerId, [string]$FrameGenId) {
    if ($UpscalerId -ieq 'off' -and $FrameGenId -and $FrameGenId -inotmatch '^(off|default)$') {
        return 'Frame generation needs an upscaler (DLSS, FSR, or XeSS) -- it will stand down while Upscaler is Off.'
    }
    return ''
}

# XeSS is chosen and its file is in none of the folders the game looks in ('' where it is, or $Root is not known).
function Get-XessFileHint([string]$UpscalerId, [string]$Root) {
    if ($UpscalerId -ine 'xess' -or -not $Root) { return '' }
    foreach ($d in @($env:XIAOHU_XESS_PATH, $env:VICTORY_XESS_PATH, $Root, (Join-Path $Root 'xess'), (Join-Path $Root 'xess\bin'), (Join-Path $Root 'target\release'))) {
        if ($d -and (Test-Path -LiteralPath (Join-Path $d 'libxess.dll') -PathType Leaf)) { return '' }
    }
    return 'The file for XeSS (libxess.dll) is not in the folder xess, so another upscaler takes its place: AMD FSR, or DLSS on an RTX card. Get-Intel-XeSS.cmd fetches the file from Intel.'
}

# A hint only (no setting changes): on a card with under 10 GB of its own memory, ray tracing on takes card memory
# that streamed textures could use. $CardMB 0 = not known yet (no hint).
# $OnByItself: a card on which Default means on (RTX 50).
function Get-RtSmallCardHint([string]$RtId, [int64]$CardMB, [int64]$BelowMB = 10000, [int64]$Card6BelowMB = 7000, [bool]$OnByItself = $false) {
    if ($OnByItself -and $RtId -in 'default', '') {
        $onHint = Get-RtSmallCardHint 'on' $CardMB $BelowMB $Card6BelowMB
        return $(if ($onHint) { "Default turns ray tracing on with RTX 50 cards. $onHint" } else { '' })
    }
    if ($RtId -ieq 'on' -and $CardMB -gt 0 -and $CardMB -lt $BelowMB) {
        if ($CardMB -lt $Card6BelowMB) {
            return 'This 6 GB card (under 10 GB) has a tight memory budget: turn ray tracing off first (turning ray tracing off frees card memory for textures and avoids out-of-VRAM crashes), turn frame generation off, and consider Texture Detail 1 level down.'
        }
        return 'This 8 GB card (under 10 GB): turning ray tracing off frees card memory for textures (sharper, fewer late textures); if you keep ray tracing on, prefer Series S 1080p, Performance scale, and step Texture Detail down 1 level if VRAM fills.'
    }
    return ''
}

# A hint only (no setting changes): on 6 GB cards, frame generation overhead (300-512 MB) risks VRAM overflow;
# on 8 GB cards, 3x+ caps to 2x and 2x fits best with ray tracing off and Series S 1080p. $CardMB 0 = no hint.
function Get-FgSmallCardHint([string]$FrameGenId, [int64]$CardMB, [int64]$Card6BelowMB = 7000, [int64]$Card8BelowMB = 10000, [bool]$Keep = $false) {
    if (-not $FrameGenId -or $FrameGenId -imatch '^(off|default|0)$' -or $CardMB -le 0 -or $CardMB -ge $Card8BelowMB) {
        return ''
    }
    if ($CardMB -lt $Card6BelowMB) {
        return '6 GB card: turn ray tracing off first and turn frame generation off to avoid VRAM overflow stutter or crashes (or use the opt-in 6 GB VRAM profile).'
    }
    if (-not $Keep -and $FrameGenId -imatch '^[3-6]x?$') {
        return '8 GB card: frame generation is capped at 2x to stay inside VRAM budget (turn frame generation off if VRAM stays tight).'
    }
    return '8 GB card: 2x frame generation fits best on Series S 1080p with ray tracing off; if VRAM fills, turn frame generation off or step Texture Detail down 1 level.'
}

# Builds the structured settings model from the JSON schema, victory-settings.txt entries, locale catalog, and launcher.ini.
function New-F1SettingsModel($Schema, $Entries, [hashtable]$LocaleInfo, [hashtable]$LegacyIni = @{}, [string]$GpuName = '', [int64]$CardMB = 0, [int64]$Card8BelowMB = 10000, [string]$XessRoot = '') {
    $msgs = $LocaleInfo.Messages
    $keyMap = Get-EntriesKeyMap $Entries
    $managed = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    foreach ($mk in @($Schema.managed_keys)) { [void]$managed.Add([string]$mk) }
    $isIntelGpu = [bool]($GpuName -and (
        ((Get-Command Test-IntelCard -ErrorAction SilentlyContinue) -and (Test-IntelCard $GpuName)) -or
        ($GpuName -notmatch 'NVIDIA|GeForce|Quadro|TITAN|Tesla|Radeon|\bAMD\b' -and $GpuName -match '\bIntel\b|\bArc\b')
    ))
    $isAmdGpu = [bool]($GpuName -and (Get-Command Test-AmdCard -ErrorAction SilentlyContinue) -and (Test-AmdCard $GpuName))
    $notNvidia = $isIntelGpu -or $isAmdGpu
    # On Intel's cards FSR makes 2x at most; a saved 3x or more starts as that only with this switch (MVFG makes it).
    $keepSavedX = (Get-Command Test-FgSavedX -ErrorAction SilentlyContinue) -and (Test-FgSavedX $keyMap $null)
    $intelKeepsMore = $isIntelGpu -and $keepSavedX
    # NVIDIA too, but with neither DLSS nor ray tracing.
    $isGtx16 = [bool]($GpuName -and (Get-Command Test-Gtx16Card -ErrorAction SilentlyContinue) -and (Test-Gtx16Card $GpuName))

    $itemsById = @{}
    $allItems = New-Object System.Collections.ArrayList
    $legacyMigrations = New-Object System.Collections.ArrayList

    $pagesOut = New-Object System.Collections.ArrayList
    foreach ($p in @($Schema.pages)) {
        $pageId = [string]$p.id
        $pLabel = Resolve-LocaleText $msgs ([string]$p.label_key) ([string]$p.label_fallback)
        $pAbout = Resolve-LocaleText $msgs ([string]$p.about_key) ([string]$p.about_fallback)
        $pageSettings = @($Schema.settings | Where-Object { [string]$_.page -eq $pageId })

        $sectionsOut = New-Object System.Collections.ArrayList
        $secMap = @{}
        $flatItems = New-Object System.Collections.ArrayList

        foreach ($s in $pageSettings) {
            $sid = [string]$s.id
            if ($notNvidia -and $sid -in @('reflex', 'dlss_preset', 'mfg_unlocker')) { continue }
            if ($isIntelGpu -and $sid -eq 'antilag2') { continue }
            if ($isGtx16 -and $sid -in @('dlss_preset', 'mfg_unlocker', 'ray_tracing', 'dlss_rr_shadows', 'steady_shadows', 'reflection_rays')) { continue }
            $curInfo = Get-F1SettingCurrentValue $s $keyMap $LegacyIni
            $choices = New-Object System.Collections.ArrayList
            foreach ($v in @($s.values)) {
                $vid = [string]$v.id
                if ($isGtx16 -and $sid -in @('upscaler', 'frame_generator', 'fg_type') -and $vid -ieq 'dlss') { continue }
                if ($notNvidia) {
                    if ($sid -eq 'upscaler' -and $vid -ieq 'dlss') { continue }
                    if ($sid -in @('frame_generator', 'fg_type') -and $vid -in @('dlss', 'vfg')) { continue }
                    if ($isIntelGpu -and -not $intelKeepsMore -and $sid -eq 'frame_generation' -and $vid -match '^[3-6]x$') { continue }
                }
                $lbl = Format-F1ChoiceLabel $msgs $v
                if ($isIntelGpu -and $sid -eq 'upscaler' -and $vid -ieq 'default') {
                    $lbl = $lbl -replace 'DLSS\s*/\s*(?:XeSS\s*/\s*)?FSR', 'XeSS / FSR'
                } elseif (($isAmdGpu -or $isGtx16) -and $sid -eq 'upscaler' -and $vid -ieq 'default') {
                    $lbl = $lbl -replace 'DLSS\s*/\s*(?:XeSS\s*/\s*)?FSR', 'FSR'
                } elseif (($notNvidia -or $isGtx16) -and $sid -in @('frame_generator', 'fg_type') -and $vid -ieq 'default') {
                    $lbl = $lbl -replace 'DLSS\s*/\s*FSR', 'FSR'
                }
                [void]$choices.Add([pscustomobject]@{
                        Id    = $vid
                        Value = [string]$v.value
                        Label = $lbl
                        Spec  = $v
                    })
            }
            $item = [pscustomobject]@{
                Id            = [string]$s.id
                Page          = $pageId
                Section       = if ($s.section) { [string]$s.section } else { '' }
                Label         = (Resolve-LocaleText $msgs ([string]$s.label_key) ([string]$s.label_fallback))
                About         = (Resolve-LocaleText $msgs ([string]$s.about_key) ([string]$s.about_fallback))
                Hint          = ''
                Key           = [string]$s.key
                Kind          = [string]$s.kind
                DefaultId     = [string]$s.default
                RestartNeeded = [bool]$s.restart_needed
                CurrentId     = [string]$curInfo.ValueId
                FromLegacyIni = [bool]$curInfo.FromLegacyIni
                LegacyKey     = [string]$curInfo.LegacyKey
                Choices       = @($choices)
                Spec          = $s
            }
            [void]$allItems.Add($item)
            if (-not $itemsById.ContainsKey($item.Id)) {
                $itemsById[$item.Id] = $item
                if ($item.FromLegacyIni) {
                    [void]$legacyMigrations.Add($item)
                }
            }
            [void]$flatItems.Add($item)

            if ($s.section) {
                $secId = [string]$s.section
                if (-not $secMap.ContainsKey($secId)) {
                    $secLabel = Resolve-LocaleText $msgs ([string]$s.section_label_key) ([string]$s.section_label_fallback)
                    $secObj = [pscustomobject]@{
                        Id    = $secId
                        Label = $secLabel
                        Items = (New-Object System.Collections.ArrayList)
                    }
                    $secMap[$secId] = $secObj
                    [void]$sectionsOut.Add($secObj)
                }
                [void]$secMap[$secId].Items.Add($item)
            }
        }

        [void]$pagesOut.Add([pscustomobject]@{
                Id       = $pageId
                Label    = $pLabel
                About    = $pAbout
                Sections = @($sectionsOut)
                Items    = @($flatItems)
            })
    }

    $upCurId = if ($itemsById.ContainsKey('upscaler')) { [string]$itemsById['upscaler'].CurrentId } else { '' }
    $fgCurId = if ($itemsById.ContainsKey('frame_generation')) { [string]$itemsById['frame_generation'].CurrentId } else { '' }
    $fgNeedsUpscalerHint = Get-FgNeedsUpscalerHint $upCurId $fgCurId
    if ($itemsById.ContainsKey('frame_generation')) {
        # Whether 3x and more stay so at a start, by the rule of the start itself: with XIAOHU_FG_SAVED_X DLSS is still held to
        # 2x on these cards. (The screen's rate, which can hold it too, says nothing of the card's memory: a fast one.)
        $fgKept = $keepSavedX
        if ($fgCurId -match '^([3-6])x?$' -and (Get-Command Resolve-FrameGenTimes -ErrorAction SilentlyContinue)) {
            $fgX = [int]$Matches[1]
            $fgBy = if ($itemsById.ContainsKey('frame_generator')) { [string]$itemsById['frame_generator'].CurrentId } else { '' }
            if (-not $fgBy -or $fgBy -eq 'default') { $fgBy = 'auto' }
            $fgKept = (Resolve-FrameGenTimes $fgX $fgBy (Test-CardWithoutDlss $GpuName) $CardMB ((Get-NamedLine 'FG_NO_8GB_CAP' $keyMap $null) -eq '1') { 240 } $keepSavedX).Why -notin 'memory', 'fsr'
        }
        $itemsById['frame_generation'].Hint = if ($fgNeedsUpscalerHint) { $fgNeedsUpscalerHint } else { Get-FgSmallCardHint $fgCurId $CardMB 7000 $Card8BelowMB $fgKept }
    }
    if ($itemsById.ContainsKey('upscaler')) {
        $itemsById['upscaler'].Hint = Get-XessFileHint $upCurId $XessRoot
    }
    if ($itemsById.ContainsKey('ray_tracing')) {
        $itemsById['ray_tracing'].Hint = Get-RtSmallCardHint ([string]$itemsById['ray_tracing'].CurrentId) $CardMB $Card8BelowMB 7000 (
            (Get-Command Test-RtOnByItself -ErrorAction SilentlyContinue) -and (Test-RtOnByItself $GpuName))
    }

    return [pscustomobject]@{
        Version             = [int]$Schema.version
        Header              = if ($Schema.header) { [string]$Schema.header } else { $DefaultSettingsHeader }
        LocaleTag           = [string]$LocaleInfo.Tag
        Pages               = @($pagesOut)
        AllItems            = @($allItems)
        ItemsById           = $itemsById
        ManagedKeys         = $managed
        LegacyMigrations    = @($legacyMigrations)
        FgNeedsUpscalerHint = $fgNeedsUpscalerHint
    }
}

# Writes a setting choice into $Entries using the exact key(s) from the schema while keeping foreign lines & comments.
function Apply-F1SettingToEntries($SettingSpec, [string]$ChoiceId, $Entries, [string]$Header = '') {
    $chosen = $null
    foreach ($v in @($SettingSpec.values)) {
        if ([string]$v.id -ieq $ChoiceId) { $chosen = $v; break }
    }
    if ($null -eq $chosen) {
        throw "unknown choice '$ChoiceId' for setting '$($SettingSpec.id)'"
    }
    Ensure-SettingsHeader $Entries $Header
    $writtenKeys = @{}
    foreach ($w in @($chosen.writes)) {
        $wk = [string]$w.key
        [void](Set-SettingEntry $Entries $wk ([string]$w.value))
        $writtenKeys[$wk.ToUpperInvariant()] = $true
    }
    if ($SettingSpec.PSObject.Properties['read_keys'] -and $SettingSpec.read_keys) {
        $aliasMap = Get-EntriesKeyMap $Entries
        foreach ($rkRaw in @($SettingSpec.read_keys)) {
            $rk = [string]$rkRaw
            if (-not $rk -or $writtenKeys.ContainsKey($rk.ToUpperInvariant())) { continue }
            if ($aliasMap.ContainsKey($rk) -and "$($aliasMap[$rk])".Trim() -ne '') {
                [void](Set-SettingEntry $Entries $rk '')
            }
        }
    }
    if ($chosen.PSObject.Properties['clear_if'] -and $chosen.clear_if) {
        $map = Get-EntriesKeyMap $Entries
        foreach ($rule in @($chosen.clear_if)) {
            $rk = [string]$rule.key
            if ($map.ContainsKey($rk) -and "$($map[$rk])".Trim() -ieq [string]$rule.when_value) {
                [void](Set-SettingEntry $Entries $rk '')
            }
        }
    }
}

# One-time migration: moves any F1 setting found only in an older launcher.ini into victory-settings.txt
# and removes the moved key from launcher.ini (never touching `mode` or other launcher-only keys).
function Invoke-LegacyIniMigration([string]$Dir, $Model, $Entries) {
    if (-not $Model.LegacyMigrations -or $Model.LegacyMigrations.Count -eq 0) { return 0 }
    $ini = Read-LauncherIni $Dir
    $moved = 0
    foreach ($item in @($Model.LegacyMigrations)) {
        Apply-F1SettingToEntries $item.Spec $item.CurrentId $Entries $Model.Header
        if ($item.LegacyKey -and $ini.ContainsKey($item.LegacyKey)) {
            $ini.Remove($item.LegacyKey)
        }
        $moved++
    }
    if ($moved -gt 0) {
        Write-SettingsFile (Join-Path $Dir $SettingsName) $Entries
        Write-LauncherIni $Dir $ini
    }
    return $moved
}

function Get-SelfTestSchemaFixture {
    $brand = $script:XiaohuBrand
    $raw = @'
{
  "version": 1,
  "header": "# Saved by @@BRAND@@ F1 settings menu; applied over play settings at start (empty = unset).",
  "pages": [
    {"id": "xiaohu", "label_key": "menu.page.xiaohu", "label_fallback": "Xiaohu", "about_key": "menu.page_about.xiaohu", "about_fallback": "@@BRAND@@ - Upscaling, Frame Gen, Overlays, DualSense & Saves."},
    {"id": "controller", "label_key": "menu.page.controller", "label_fallback": "Controller", "about_key": "menu.page_about.controller", "about_fallback": "Sticks, vibration, PlayStation controllers and what each button does."},
    {"id": "picture", "label_key": "menu.page.picture", "label_fallback": "Picture", "about_key": "menu.page_about.picture", "about_fallback": "Read in the title's code."},
    {"id": "untested", "label_key": "menu.page.untested", "label_fallback": "Untested", "about_key": "menu.page_about.untested", "about_fallback": "Read by the title; their effect on this host is not known."}
  ],
  "sections": [
    {"id": "visual", "page": "xiaohu", "label_key": "menu.section.visual", "label_fallback": "VISUAL / UPSCALING"},
    {"id": "framegen", "page": "xiaohu", "label_key": "menu.section.framegen", "label_fallback": "FRAME GEN / PERFORMANCE"},
    {"id": "display", "page": "xiaohu", "label_key": "menu.section.display", "label_fallback": "DISPLAY / OVERLAYS"},
    {"id": "controls", "page": "xiaohu", "label_key": "menu.section.controls", "label_fallback": "CONTROLS / INPUT"},
    {"id": "pad_sticks", "page": "controller", "label_key": "menu.section.pad_sticks", "label_fallback": "STICKS AND TRIGGERS"},
    {"id": "playstation", "page": "controller", "label_key": "menu.section.playstation", "label_fallback": "PLAYSTATION CONTROLLER"},
    {"id": "pad_buttons", "page": "controller", "label_key": "menu.section.pad_buttons", "label_fallback": "BUTTONS"}
  ],
  "managed_keys": [
    "XIAOHU_DS_LIGHTBAR", "XIAOHU_PAD_BIND_A", "XIAOHU_PAD_BIND_B", "XIAOHU_PAD_LEFT_CURVE", "XIAOHU_PAD_LEFT_SENS",
    "VICTORY_ANTILAG2", "VICTORY_DLSS_PRESET", "VICTORY_DS5_ICONS", "VICTORY_DS5_TRIGGERS", "VICTORY_FPS_LINE",
    "VICTORY_FRAME_INTERVAL_MS", "VICTORY_HW_RT", "VICTORY_MENU_DLSS", "VICTORY_MENU_FG_TYPE",
    "VICTORY_MENU_FPS", "VICTORY_MENU_FRAMEGEN", "VICTORY_MENU_RES", "VICTORY_MNK",
    "VICTORY_NIS_SHARPEN", "VICTORY_PANEL", "VICTORY_PC_FSR", "VICTORY_REFLEX",
    "VICTORY_RESOLUTION", "VICTORY_UPSCALER", "XIAOHU_DISPLAY_MODE", "XIAOHU_LANGUAGE",
    "XIAOHU_BRAIN", "XIAOHU_BRAIN_NEURAL", "XIAOHU_SKIP_HIDDEN", "XIAOHU_TUNE", "XIAOHU_CONSOLE_PACE", "XIAOHU_FAST_DETAIL", "XIAOHU_FG_AUTO", "XIAOHU_LOAD_GOVERNOR", "XIAOHU_PRESET_KEY", "XIAOHU_ROAD_AHEAD",
    "XIAOHU_AMBIENT_ROOM_NEAR", "XIAOHU_FG_EVEN_SHOW", "XIAOHU_GI_FRESH", "XIAOHU_REFL_RAYS_HIGH", "XIAOHU_SETTING_GRASS_LOD",
    "XIAOHU_HDR", "XIAOHU_HDR_MAX_NITS", "XIAOHU_HDR_PAPER_WHITE", "XIAOHU_LOAD_TIP",
    "XIAOHU_MFG_UNLOCKER", "XIAOHU_MNK_PRESET", "XIAOHU_SETTING_GAMMA", "XIAOHU_SETTING_WATER_QUALITY", "XIAOHU_SKIP_INTRO", "XIAOHU_VSYNC"
  ],
  "settings": [
    {
      "id": "upscaler", "page": "xiaohu", "section": "visual",
      "section_label_key": "menu.section.visual", "section_label_fallback": "VISUAL / UPSCALING",
      "label_key": "setting.upscaler.label", "label_fallback": "Upscaler",
      "about_key": "setting.upscaler.about", "about_fallback": "Upscaler backend.",
      "key": "VICTORY_UPSCALER", "read_keys": ["VICTORY_UPSCALER", "XIAOHU_UPSCALER"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id": "default", "value": "", "label_key": "menu.value.default", "label_detail_key": null, "label_detail_fallback": "DLSS / XeSS / FSR", "label_fallback": "Default (DLSS / XeSS / FSR)", "aliases": ["", "default"], "writes": [{"key": "VICTORY_UPSCALER", "value": ""}, {"key": "VICTORY_PC_FSR", "value": ""}], "clear_if": [{"key": "VICTORY_MENU_DLSS", "when_value": "off"}]},
        {"id": "off", "value": "off", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["off", "0"], "writes": [{"key": "VICTORY_UPSCALER", "value": ""}, {"key": "VICTORY_MENU_DLSS", "value": "off"}, {"key": "VICTORY_PC_FSR", "value": ""}], "match_when": [{"key": "VICTORY_MENU_DLSS", "values": ["off", "0"]}]},
        {"id": "dlss", "value": "dlss", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "DLSS", "aliases": ["dlss", "1"], "writes": [{"key": "VICTORY_UPSCALER", "value": "dlss"}, {"key": "VICTORY_PC_FSR", "value": ""}], "clear_if": [{"key": "VICTORY_MENU_DLSS", "when_value": "off"}]},
        {"id": "fsr", "value": "fsr", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "FSR", "aliases": ["fsr", "2"], "writes": [{"key": "VICTORY_UPSCALER", "value": "fsr"}, {"key": "VICTORY_PC_FSR", "value": "1"}], "clear_if": [{"key": "VICTORY_MENU_DLSS", "when_value": "off"}], "match_when": [{"key": "VICTORY_PC_FSR", "values": ["1", "on", "true", "yes"]}]},
        {"id": "xess", "value": "xess", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "XeSS", "aliases": ["xess", "3"], "writes": [{"key": "VICTORY_UPSCALER", "value": "xess"}, {"key": "VICTORY_PC_FSR", "value": ""}], "clear_if": [{"key": "VICTORY_MENU_DLSS", "when_value": "off"}]}
      ]
    },
    {
      "id": "upscaler_mode", "page": "xiaohu", "section": "visual",
      "section_label_key": "menu.section.visual", "section_label_fallback": "VISUAL / UPSCALING",
      "label_key": "setting.upscaler_mode.label", "label_fallback": "Upscaler Mode",
      "about_key": "setting.upscaler_mode.about", "about_fallback": "Render scale mode.",
      "key": "VICTORY_MENU_DLSS", "read_keys": ["VICTORY_MENU_DLSS", "XIAOHU_UPSCALER_SCALE", "VICTORY_UPSCALER_SCALE"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id": "default", "value": "", "label_key": "menu.value.default", "label_detail_key": "menu.choice.performance", "label_detail_fallback": "Performance", "label_fallback": "Default (Performance)", "aliases": ["", "default"], "writes": [{"key": "VICTORY_MENU_DLSS", "value": ""}]},
        {"id": "native", "value": "dlaa", "label_key": "menu.choice.native", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Native / DLAA", "aliases": ["dlaa", "native", "1.0", "1"], "writes": [{"key": "VICTORY_MENU_DLSS", "value": "dlaa"}]},
        {"id": "ultra quality", "value": "ultraquality", "label_key": "menu.choice.ultra_quality", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Ultra Quality", "aliases": ["ultraquality", "ultra quality", "ultra_quality", "ultra-quality", "0.77"], "writes": [{"key": "VICTORY_MENU_DLSS", "value": "ultraquality"}]},
        {"id": "quality", "value": "quality", "label_key": "menu.choice.quality", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Quality", "aliases": ["quality", "0.6667", "0.667"], "writes": [{"key": "VICTORY_MENU_DLSS", "value": "quality"}]},
        {"id": "balanced", "value": "balanced", "label_key": "menu.choice.balanced", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Balanced", "aliases": ["balanced", "0.58"], "writes": [{"key": "VICTORY_MENU_DLSS", "value": "balanced"}]},
        {"id": "performance", "value": "performance", "label_key": "menu.choice.performance", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Performance", "aliases": ["performance", "0.5"], "writes": [{"key": "VICTORY_MENU_DLSS", "value": "performance"}]},
        {"id": "ultra performance", "value": "ultraperformance", "label_key": "menu.choice.ultra_performance", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Ultra Performance", "aliases": ["ultraperformance", "ultra performance", "ultra_performance", "ultra-performance", "0.3333", "0.333"], "writes": [{"key": "VICTORY_MENU_DLSS", "value": "ultraperformance"}]}
      ]
    },
    {
      "id": "resolution", "page": "xiaohu", "section": "visual",
      "section_label_key": "menu.section.visual", "section_label_fallback": "VISUAL / UPSCALING",
      "label_key": "setting.resolution.label", "label_fallback": "Resolution",
      "about_key": "setting.resolution.about", "about_fallback": "Output size.",
      "key": "VICTORY_RESOLUTION", "read_keys": ["VICTORY_RESOLUTION", "XIAOHU_RESOLUTION", "VICTORY_MENU_RES"],
      "kind": "choice", "default": "default", "restart_needed": true,
      "values": [
        {"id": "default", "value": "", "label_key": "menu.value.default", "label_detail_key": "menu.value.title", "label_detail_fallback": "Title", "label_fallback": "Default (Title)", "aliases": ["", "default"], "writes": [{"key": "VICTORY_MENU_RES", "value": ""}, {"key": "VICTORY_RESOLUTION", "value": ""}]},
        {"id": "3840x2160", "value": "3840x2160", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "3840x2160", "aliases": ["3840x2160", "4k"], "writes": [{"key": "VICTORY_MENU_RES", "value": "4k"}, {"key": "VICTORY_RESOLUTION", "value": "3840x2160"}]},
        {"id": "2560x1440", "value": "2560x1440", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "2560x1440", "aliases": ["2560x1440", "1440"], "writes": [{"key": "VICTORY_MENU_RES", "value": "1440"}, {"key": "VICTORY_RESOLUTION", "value": "2560x1440"}]},
        {"id": "1920x1080", "value": "1920x1080", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "1920x1080", "aliases": ["1920x1080", "1080"], "writes": [{"key": "VICTORY_MENU_RES", "value": "1080"}, {"key": "VICTORY_RESOLUTION", "value": "1920x1080"}]}
      ]
    },
    {
      "id": "ray_tracing", "page": "xiaohu", "section": "visual",
      "section_label_key": "menu.section.visual", "section_label_fallback": "VISUAL / UPSCALING",
      "label_key": "setting.ray_tracing.label", "label_fallback": "Ray Tracing (HW DXR)",
      "about_key": "setting.ray_tracing.about", "about_fallback": "Hardware DXR.",
      "key": "VICTORY_HW_RT", "read_keys": ["VICTORY_HW_RT", "XIAOHU_HW_RT"],
      "kind": "toggle", "default": "off", "restart_needed": true,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false"], "writes": [{"key": "VICTORY_HW_RT", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true"], "writes": [{"key": "VICTORY_HW_RT", "value": "1"}]}
      ]
    },
    {
      "id": "steady_shadows", "page": "xiaohu", "section": "visual",
      "section_label_key": "menu.section.visual", "section_label_fallback": "VISUAL / UPSCALING",
      "label_key": "setting.steady_shadows.label", "label_fallback": "Steadier shadows on moving things",
      "about_key": "setting.steady_shadows.about", "about_fallback": "Takes the dark grain out of the shade on and behind people and cars that move. Fine creases in the shade can look a bit softer. Changes at once. Needs ray tracing.",
      "key": "XIAOHU_GI_FRESH", "read_keys": ["XIAOHU_GI_FRESH", "VICTORY_GI_FRESH"],
      "kind": "toggle", "default": "off", "restart_needed": false,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_GI_FRESH", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes", "2", "strong"], "writes": [{"key": "XIAOHU_GI_FRESH", "value": "1"}]}
      ]
    },
    {
      "id": "reflection_rays", "page": "xiaohu", "section": "visual",
      "section_label_key": "menu.section.visual", "section_label_fallback": "VISUAL / UPSCALING",
      "label_key": "setting.reflection_rays.label", "label_fallback": "Reflection rays",
      "about_key": "setting.reflection_rays.about", "about_fallback": "More shoots more rays for reflections on glass, floors and car paint, so they look cleaner. Costs about 0.5 ms a frame. Your own Global illumination quality and the Performance preset win over it. Takes effect after a restart. Needs ray tracing.",
      "key": "XIAOHU_REFL_RAYS_HIGH", "read_keys": ["XIAOHU_REFL_RAYS_HIGH", "VICTORY_REFL_RAYS_HIGH"],
      "kind": "choice", "default": "normal", "restart_needed": true,
      "values": [
        {"id": "normal", "value": "0", "label_key": "menu.choice.normal", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Normal", "aliases": ["0", "normal", "off", "false", "no"], "writes": [{"key": "XIAOHU_REFL_RAYS_HIGH", "value": "0"}]},
        {"id": "more", "value": "1", "label_key": "menu.choice.more", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "More", "aliases": ["1", "more", "on", "true", "yes"], "writes": [{"key": "XIAOHU_REFL_RAYS_HIGH", "value": "1"}]}
      ]
    },
    {
      "id": "room_light", "page": "xiaohu", "section": "visual",
      "section_label_key": "menu.section.visual", "section_label_fallback": "VISUAL / UPSCALING",
      "label_key": "setting.room_light.label", "label_fallback": "Room light (experimental)",
      "about_key": "setting.room_light.about", "about_fallback": "Experimental: keeps rooms from turning milky while a window is in view and dark once it is not. Takes effect after a restart. Only for when ray tracing is off.",
      "key": "XIAOHU_AMBIENT_ROOM_NEAR", "read_keys": ["XIAOHU_AMBIENT_ROOM_NEAR", "VICTORY_AMBIENT_ROOM_NEAR"],
      "kind": "toggle", "default": "off", "restart_needed": true,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_AMBIENT_ROOM_NEAR", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_AMBIENT_ROOM_NEAR", "value": "1"}]}
      ]
    },
    {
      "id": "graphics_preset", "page": "xiaohu", "section": "visual",
      "section_label_key": "menu.section.visual", "section_label_fallback": "VISUAL / UPSCALING",
      "label_key": "setting.graphics_preset.label", "label_fallback": "Graphics preset",
      "about_key": "setting.graphics_preset.about", "about_fallback": "Which of the game's own presets it starts with. Series S is the one of the console, as before (or Series X's, if you start as that). Low is a lighter one: simpler light, grass, fog and distance, for about 4 % more fps (measured on an RTX 4070). Settings you chose yourself still count. Takes effect after a restart.",
      "key": "XIAOHU_PRESET_KEY", "read_keys": ["XIAOHU_PRESET_KEY", "VICTORY_PRESET_KEY"],
      "kind": "choice", "default": "series_s", "restart_needed": true,
      "values": [
        {"id": "series_s", "value": "", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Series S", "aliases": ["", "series_s", "Series S", "default"], "writes": [{"key": "XIAOHU_PRESET_KEY", "value": ""}]},
        {"id": "low", "value": "0x7c3f7b63", "label_key": "menu.choice.low", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Low", "aliases": ["0x7c3f7b63", "low", "7c3f7b63"], "writes": [{"key": "XIAOHU_PRESET_KEY", "value": "0x7c3f7b63"}]}
      ]
    },
    {
      "id": "frame_generation", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.frame_generation.label", "label_fallback": "Frame Generation",
      "about_key": "setting.frame_generation.about", "about_fallback": "Frame generation multiplier. Frame generation needs an upscaler (DLSS, FSR, or XeSS).",
      "key": "VICTORY_MENU_FRAMEGEN", "read_keys": ["VICTORY_MENU_FRAMEGEN", "XIAOHU_FRAME_GENERATION", "XIAOHU_FRAMEGEN", "XIAOHU_FRAMEGEN_X"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id": "default", "value": "", "label_key": "menu.value.default", "label_detail_key": "menu.choice.off", "label_detail_fallback": "Off", "label_fallback": "Default (Off)", "aliases": ["", "default"], "writes": [{"key": "VICTORY_MENU_FRAMEGEN", "value": ""}]},
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off"], "writes": [{"key": "VICTORY_MENU_FRAMEGEN", "value": "0"}]},
        {"id": "2x", "value": "2", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "2X", "aliases": ["2", "2x"], "writes": [{"key": "VICTORY_MENU_FRAMEGEN", "value": "2"}]},
        {"id": "3x", "value": "3", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "3X", "aliases": ["3", "3x"], "writes": [{"key": "VICTORY_MENU_FRAMEGEN", "value": "3"}]},
        {"id": "4x", "value": "4", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "4X", "aliases": ["4", "4x"], "writes": [{"key": "VICTORY_MENU_FRAMEGEN", "value": "4"}]}
      ]
    },
    {
      "id": "mfg_unlocker", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.mfg_unlocker.label", "label_fallback": "MFG Unlocker: DLSS frame generation on RTX 20/30, 3x/4x on RTX 40 (beta)",
      "about_key": "setting.mfg_unlocker.about", "about_fallback": "RTX 20/30: downloads and loads the community MFG Unlocker so DLSS frame generation works (needs Get-NVIDIA-DLSS.cmd once). RTX 40: patches NVIDIA's frame-generation file in memory to allow 3x/4x. RTX 50 does not need it; 8 GB cards stay at 2x. Takes effect after a restart.",
      "key": "XIAOHU_MFG_UNLOCKER", "read_keys": ["XIAOHU_MFG_UNLOCKER", "VICTORY_MFG_UNLOCKER"],
      "kind": "toggle", "default": "off", "restart_needed": true,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no", "", "default"], "writes": [{"key": "XIAOHU_MFG_UNLOCKER", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_MFG_UNLOCKER", "value": "1"}]}
      ]
    },
    {
      "id": "frame_generator", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.frame_generator.label", "label_fallback": "Frame Generator",
      "about_key": "setting.frame_generator.about", "about_fallback": "Frame generation backend.",
      "key": "VICTORY_MENU_FG_TYPE", "read_keys": ["VICTORY_MENU_FG_TYPE", "XIAOHU_FRAME_GENERATOR", "VICTORY_FRAME_GENERATOR"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id": "default", "value": "auto", "label_key": "menu.value.default", "label_detail_key": null, "label_detail_fallback": "DLSS / FSR", "label_fallback": "Default (DLSS / FSR)", "aliases": ["auto", "default", ""], "writes": [{"key": "VICTORY_MENU_FG_TYPE", "value": "auto"}]},
        {"id": "dlss", "value": "dlss", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "DLSS", "aliases": ["dlss", "1"], "writes": [{"key": "VICTORY_MENU_FG_TYPE", "value": "dlss"}]},
        {"id": "fsr", "value": "fsr", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "FSR", "aliases": ["fsr", "fsr3", "fsr4", "2"], "writes": [{"key": "VICTORY_MENU_FG_TYPE", "value": "fsr"}]},
        {"id": "mvfg", "value": "mvfg", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "MVFG", "aliases": ["mvfg", "vfg", "3"], "writes": [{"key": "VICTORY_MENU_FG_TYPE", "value": "mvfg"}]}
      ]
    },
    {
      "id": "even_frames", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.even_frames.label", "label_fallback": "Even frames",
      "about_key": "setting.even_frames.about", "about_fallback": "With frame generation, the real frame often shows up too soon after the generated one, and then comes a longer gap. On spaces them evenly, so motion looks smoother. The picture reacts about 3 ms later (about 6 ms with a 30 fps cap). Works at 2x and does little with V-Sync. On by itself only with DLSS: for FSR or MVFG, choose Off and then On. Changes at once.",
      "key": "XIAOHU_FG_EVEN_SHOW", "read_keys": ["XIAOHU_FG_EVEN_SHOW", "VICTORY_FG_EVEN_SHOW"],
      "kind": "toggle", "default": "on", "restart_needed": false,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_FG_EVEN_SHOW", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_FG_EVEN_SHOW", "value": "1"}]}
      ]
    },
    {
      "id": "fg_by_load", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.fg_by_load.label", "label_fallback": "2x or 3x by load",
      "about_key": "setting.fg_by_load.about", "about_fallback": "Frame generation runs at 2x, and at 3x while the game's own frame rate stays low, so that the picture stays near your monitor's rate. At 3x the picture reacts a little later, and more of what you see is generated. Needs frame generation at 2x or 3x, with MVFG as the generator or a card that offers 3x by itself. Not tested much yet. Changes at once.",
      "key": "XIAOHU_FG_AUTO", "read_keys": ["XIAOHU_FG_AUTO", "VICTORY_FG_AUTO"],
      "kind": "toggle", "default": "off", "restart_needed": false,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_FG_AUTO", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes", "auto", "monitor"], "writes": [{"key": "XIAOHU_FG_AUTO", "value": "1"}]}
      ]
    },
    {
      "id": "reflex", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.reflex.label", "label_fallback": "NVIDIA Reflex",
      "about_key": "setting.reflex.about", "about_fallback": "NVIDIA low latency mode.",
      "key": "VICTORY_REFLEX", "read_keys": ["VICTORY_REFLEX", "XIAOHU_REFLEX"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id": "default", "value": "", "label_key": "menu.value.default", "label_detail_key": "menu.choice.on", "label_detail_fallback": "On", "label_fallback": "Default (On)", "aliases": ["", "default"], "writes": [{"key": "VICTORY_REFLEX", "value": ""}]},
        {"id": "off", "value": "off", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["off", "0", "false"], "writes": [{"key": "VICTORY_REFLEX", "value": "off"}]},
        {"id": "on", "value": "on", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["on", "1", "true"], "writes": [{"key": "VICTORY_REFLEX", "value": "on"}]},
        {"id": "boost", "value": "boost", "label_key": "menu.choice.boost", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Boost", "aliases": ["boost", "2"], "writes": [{"key": "VICTORY_REFLEX", "value": "boost"}]}
      ]
    },
    {
      "id": "antilag2", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.antilag2.label", "label_fallback": "Radeon Anti-Lag 2",
      "about_key": "setting.antilag2.about", "about_fallback": "AMD Radeon Anti-Lag 2 low latency mode.",
      "key": "VICTORY_ANTILAG2", "read_keys": ["VICTORY_ANTILAG2", "XIAOHU_ANTILAG2"],
      "kind": "toggle", "default": "off", "restart_needed": false,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no", "", "default"], "writes": [{"key": "VICTORY_ANTILAG2", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "VICTORY_ANTILAG2", "value": "1"}]}
      ]
    },
    {
      "id": "frame_rate", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.frame_rate.label", "label_fallback": "Frame-Rate Cap",
      "about_key": "setting.frame_rate.about", "about_fallback": "Frame-rate cap.",
      "key": "VICTORY_MENU_FPS", "read_keys": ["VICTORY_MENU_FPS", "XIAOHU_FRAME_RATE", "XIAOHU_FRAME_INTERVAL_MS"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id": "default", "value": "", "label_key": "menu.value.default", "label_detail_key": "menu.value.title", "label_detail_fallback": "Title", "label_fallback": "Default (Title)", "aliases": ["", "default"], "writes": [{"key": "VICTORY_MENU_FPS", "value": ""}, {"key": "VICTORY_FRAME_INTERVAL_MS", "value": ""}]},
        {"id": "30", "value": "30", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "30", "aliases": ["30"], "writes": [{"key": "VICTORY_MENU_FPS", "value": "30"}, {"key": "VICTORY_FRAME_INTERVAL_MS", "value": ""}]},
        {"id": "40", "value": "40", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "40", "aliases": ["40"], "writes": [{"key": "VICTORY_MENU_FPS", "value": "40"}, {"key": "VICTORY_FRAME_INTERVAL_MS", "value": ""}]},
        {"id": "60", "value": "60", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "60", "aliases": ["60"], "writes": [{"key": "VICTORY_MENU_FPS", "value": "60"}, {"key": "VICTORY_FRAME_INTERVAL_MS", "value": ""}]},
        {"id": "90", "value": "90", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "90", "aliases": ["90"], "writes": [{"key": "VICTORY_MENU_FPS", "value": "90"}, {"key": "VICTORY_FRAME_INTERVAL_MS", "value": ""}]},
        {"id": "120", "value": "120", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "120", "aliases": ["120"], "writes": [{"key": "VICTORY_MENU_FPS", "value": "120"}, {"key": "VICTORY_FRAME_INTERVAL_MS", "value": ""}]},
        {"id": "uncapped", "value": "1000", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Uncapped", "aliases": ["1000", "uncapped", "0"], "writes": [{"key": "VICTORY_MENU_FPS", "value": "1000"}, {"key": "VICTORY_FRAME_INTERVAL_MS", "value": "0"}]}
      ]
    },
    {
      "id": "adaptive_frame", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.adaptive_frame.label", "label_fallback": "Quicker controls (experimental)",
      "about_key": "setting.adaptive_frame.about", "about_fallback": "With frame generation, the game reads your controls later, closer to the picture they appear in: less delay between hand and screen, at the same frame rate. Cutscenes, menus and photo mode run as always. Does nothing without frame generation. Changes at once.",
      "key": "XIAOHU_BRAIN", "read_keys": ["XIAOHU_BRAIN", "VICTORY_BRAIN"],
      "kind": "toggle", "default": "off", "restart_needed": false,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_BRAIN", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_BRAIN", "value": "1"}]}
      ]
    },
    {
      "id": "neural_forecast", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.neural_forecast.label", "label_fallback": "Neural forecast (experimental)",
      "about_key": "setting.neural_forecast.about", "about_fallback": "With Quicker controls, a small neural network forecasts how long the graphics card needs for the next frames, and is used only while its forecasts are the better ones. Changes at once.",
      "key": "XIAOHU_BRAIN_NEURAL", "read_keys": ["XIAOHU_BRAIN_NEURAL", "VICTORY_BRAIN_NEURAL"],
      "kind": "toggle", "default": "off", "restart_needed": false,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_BRAIN_NEURAL", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_BRAIN_NEURAL", "value": "1"}]}
      ]
    },
    {
      "id": "skip_hidden", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.skip_hidden.label", "label_fallback": "Skip what you can't see (experimental)",
      "about_key": "setting.skip_hidden.about", "about_fallback": "Leaves out pieces of the scene that are hidden behind others, before the graphics card draws them. Cutscenes, menus and photo mode run as always. Changes at once.",
      "key": "XIAOHU_SKIP_HIDDEN", "read_keys": ["XIAOHU_SKIP_HIDDEN", "VICTORY_SKIP_HIDDEN"],
      "kind": "toggle", "default": "off", "restart_needed": false,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_SKIP_HIDDEN", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_SKIP_HIDDEN", "value": "1"}]}
      ]
    },
    {
      "id": "tune_pc", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.tune_pc.label", "label_fallback": "Tune for this PC (experimental)",
      "about_key": "setting.tune_pc.about", "about_fallback": "While you play, tries speed switches one by one and keeps only what is clearly faster on this PC. Only switches that leave the picture unchanged. Pauses in menus, cutscenes and loading; remembers by card, driver and version, and avoids any switch active during a crash. Changes at once.",
      "key": "XIAOHU_TUNE", "read_keys": ["XIAOHU_TUNE", "VICTORY_TUNE"],
      "kind": "toggle", "default": "off", "restart_needed": false,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_TUNE", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_TUNE", "value": "1"}]}
      ]
    },
    {
      "id": "steady_fps", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.steady_fps.label", "label_fallback": "Steady frame rate",
      "about_key": "setting.steady_fps.about", "about_fallback": "When the graphics card falls behind, this gives up what is hardest to see, step by step: first, faces, light, water out of view and puddles are worked out less often, then objects get simpler nearer to you while you move. It all comes back when there is room. It aims for your frame-rate cap (60 at most), or for 45 fps without one. No help when the processor is the limit. The gain is not measured yet. Takes effect after a restart.",
      "key": "XIAOHU_LOAD_GOVERNOR", "read_keys": ["XIAOHU_LOAD_GOVERNOR", "VICTORY_LOAD_GOVERNOR"],
      "kind": "toggle", "default": "off", "restart_needed": true,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_LOAD_GOVERNOR", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_LOAD_GOVERNOR", "value": "1"}]}
      ]
    },
    {
      "id": "fast_detail", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.fast_detail.label", "label_fallback": "Less detail while driving fast",
      "about_key": "setting.fast_detail.about", "about_fallback": "From 40 km/h on, buildings and objects turn simple closer to you, most of all at 120 km/h, where 70 % of the detail distance is left. You may see them change ahead of the car. Slow down and full detail is back within about 3 seconds; on foot, while aiming and in cutscenes it is always full. Needs an upscaler. The gain is not measured on a drive yet. Changes at once.",
      "key": "XIAOHU_FAST_DETAIL", "read_keys": ["XIAOHU_FAST_DETAIL", "VICTORY_FAST_DETAIL"],
      "kind": "toggle", "default": "off", "restart_needed": false,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_FAST_DETAIL", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes", "2"], "writes": [{"key": "XIAOHU_FAST_DETAIL", "value": "1"}]}
      ]
    },
    {
      "id": "road_ahead", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.road_ahead.label", "label_fallback": "Load ahead while driving",
      "about_key": "setting.road_ahead.about", "about_fallback": "The game asks for buildings and objects around you and does not look at your speed. On also asks for those where you will be in about 3 seconds, from 36 km/h on, so that they can be there sooner. Needs 700 MB of free graphics memory or more, and loads more at once. If things ahead of you flicker or stand there twice, turn it off. What it gains is not measured yet. Takes effect after a restart.",
      "key": "XIAOHU_ROAD_AHEAD", "read_keys": ["XIAOHU_ROAD_AHEAD", "VICTORY_ROAD_AHEAD"],
      "kind": "toggle", "default": "off", "restart_needed": true,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_ROAD_AHEAD", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes", "2", "2.5", "3", "3.5", "4"], "writes": [{"key": "XIAOHU_ROAD_AHEAD", "value": "1"}]}
      ]
    },
    {
      "id": "console_pace", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.console_pace.label", "label_fallback": "Console pace for hidden work",
      "about_key": "setting.console_pace.about", "about_fallback": "The console shows 30 frames a second, and the game does some work once a frame that hardly shows. On does it 30 times a second at any frame rate: the fine shape of faces, the upkeep of stored light (with ray tracing) and water that is out of view; the puddle map rests while it would come out the same. Faces and changing light can follow a moment later. The gain is not measured yet. Takes effect after a restart.",
      "key": "XIAOHU_CONSOLE_PACE", "read_keys": ["XIAOHU_CONSOLE_PACE", "VICTORY_CONSOLE_PACE"],
      "kind": "toggle", "default": "off", "restart_needed": true,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_CONSOLE_PACE", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_CONSOLE_PACE", "value": "1"}]}
      ]
    },
    {
      "id": "skip_intro", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.skip_intro.label", "label_fallback": "Skip intro movie",
      "about_key": "setting.skip_intro.about", "about_fallback": "Skips the opening 4K intro movie at start (saves 11-15 s). Auto plays it on the first start and skips it once a save exists; on always skips; off never skips. Takes effect at the next start.",
      "key": "XIAOHU_SKIP_INTRO", "read_keys": ["XIAOHU_SKIP_INTRO", "VICTORY_SKIP_INTRO"],
      "kind": "choice", "default": "auto", "restart_needed": true,
      "values": [
        {"id": "auto", "value": "", "label_key": "menu.choice.auto", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Auto", "aliases": ["", "auto", "default"], "writes": [{"key": "XIAOHU_SKIP_INTRO", "value": ""}]},
        {"id": "on", "value": "on", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["on", "1", "true", "yes"], "writes": [{"key": "XIAOHU_SKIP_INTRO", "value": "on"}]},
        {"id": "off", "value": "off", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["off", "0", "false", "no"], "writes": [{"key": "XIAOHU_SKIP_INTRO", "value": "off"}]}
      ]
    },
    {
      "id": "load_tip", "page": "xiaohu", "section": "framegen",
      "section_label_key": "menu.section.framegen", "section_label_fallback": "FRAME GEN / PERFORMANCE",
      "label_key": "setting.load_tip.label", "label_fallback": "Loading scene",
      "about_key": "setting.load_tip.about", "about_fallback": "Every start shows a live scene with a tip for 8 s before the world. Short ends it after about 3 s if the world is ready (nothing being read from the drive, no pipeline to be made); if it is not, the scene stays for as long as it is needed, at most its usual 8 s. Takes effect at the next start.",
      "key": "XIAOHU_LOAD_TIP", "read_keys": ["XIAOHU_LOAD_TIP", "VICTORY_LOAD_TIP"],
      "kind": "choice", "default": "short", "restart_needed": true,
      "values": [
        {"id": "short", "value": "", "label_key": "menu.choice.short", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Short", "aliases": ["", "short"], "writes": [{"key": "XIAOHU_LOAD_TIP", "value": ""}]},
        {"id": "keep", "value": "keep", "label_key": "menu.choice.full_length", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Full Length", "aliases": ["keep", "full length"], "writes": [{"key": "XIAOHU_LOAD_TIP", "value": "keep"}]}
      ]
    },
    {
      "id": "display_mode", "page": "xiaohu", "section": "display",
      "section_label_key": "menu.section.display", "section_label_fallback": "DISPLAY / OVERLAYS",
      "label_key": "look.start.display_mode.label", "label_fallback": "Window mode",
      "about_key": "look.display_filled.about", "about_fallback": "Automatic fills the screen.",
      "key": "XIAOHU_DISPLAY_MODE", "read_keys": ["XIAOHU_DISPLAY_MODE", "VICTORY_DISPLAY_MODE"],
      "kind": "choice", "default": "automatic", "restart_needed": false,
      "values": [
        {"id": "automatic", "value": "automatic", "label_key": "look.display.automatic", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Automatic (full picture)", "aliases": ["automatic", "auto", "default"], "writes": [{"key": "XIAOHU_DISPLAY_MODE", "value": "automatic"}]},
        {"id": "windowed", "value": "windowed", "label_key": "look.display.windowed", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Window", "aliases": ["windowed", "window", ""], "writes": [{"key": "XIAOHU_DISPLAY_MODE", "value": "windowed"}]},
        {"id": "borderless", "value": "borderless", "label_key": "look.display.borderless", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Full screen", "aliases": ["borderless", "fullscreen"], "writes": [{"key": "XIAOHU_DISPLAY_MODE", "value": "borderless"}]}
      ]
    },
    {
      "id": "vsync", "page": "xiaohu", "section": "display",
      "section_label_key": "menu.section.display", "section_label_fallback": "DISPLAY / OVERLAYS",
      "label_key": "setting.vsync.label", "label_fallback": "V-Sync (no tearing)",
      "about_key": "setting.vsync.about", "about_fallback": "Shows each frame at the next screen refresh to stop tearing on fixed-refresh screens; leave off for G-Sync / FreeSync (applies at next start).",
      "key": "XIAOHU_VSYNC", "read_keys": ["XIAOHU_VSYNC", "VICTORY_VSYNC"],
      "kind": "toggle", "default": "off", "restart_needed": true,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no", "", "default"], "writes": [{"key": "XIAOHU_VSYNC", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_VSYNC", "value": "1"}], "match_when": [{"key": "XIAOHU_TEARING", "values": ["0", "off", "false", "no"]}, {"key": "VICTORY_TEARING", "values": ["0", "off", "false", "no"]}]}
      ]
    },
    {
      "id": "hdr", "page": "xiaohu", "section": "display",
      "section_label_key": "menu.section.display", "section_label_fallback": "DISPLAY / OVERLAYS",
      "label_key": "setting.hdr.label", "label_fallback": "HDR",
      "about_key": "setting.hdr.about", "about_fallback": "HDR10 output for an HDR monitor. Windows HDR must be on.",
      "key": "XIAOHU_HDR", "read_keys": ["XIAOHU_HDR", "VICTORY_HDR"],
      "kind": "toggle", "default": "off", "restart_needed": true,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off", "false", "no"], "writes": [{"key": "XIAOHU_HDR", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on", "true", "yes"], "writes": [{"key": "XIAOHU_HDR", "value": "1"}]}
      ]
    },
    {
      "id": "hdr_peak", "page": "xiaohu", "section": "display",
      "section_label_key": "menu.section.display", "section_label_fallback": "DISPLAY / OVERLAYS",
      "label_key": "setting.hdr_peak.label", "label_fallback": "HDR peak brightness",
      "about_key": "setting.hdr_peak.about", "about_fallback": "Brightest light with HDR on.",
      "key": "XIAOHU_HDR_MAX_NITS", "read_keys": ["XIAOHU_HDR_MAX_NITS", "VICTORY_HDR_MAX_NITS"],
      "kind": "choice", "default": "auto", "restart_needed": true,
      "values": [
        {"id": "auto", "value": "", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Auto (display)", "aliases": ["", "auto", "Auto (display)"], "writes": [{"key": "XIAOHU_HDR_MAX_NITS", "value": ""}]},
        {"id": "600", "value": "600", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "600 nits", "aliases": ["600", "600 nits"], "writes": [{"key": "XIAOHU_HDR_MAX_NITS", "value": "600"}]},
        {"id": "1000", "value": "1000", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "1000 nits", "aliases": ["1000", "1000 nits"], "writes": [{"key": "XIAOHU_HDR_MAX_NITS", "value": "1000"}]}
      ]
    },
    {
      "id": "hdr_paper_white", "page": "xiaohu", "section": "display",
      "section_label_key": "menu.section.display", "section_label_fallback": "DISPLAY / OVERLAYS",
      "label_key": "setting.hdr_paper_white.label", "label_fallback": "HDR UI brightness",
      "about_key": "setting.hdr_paper_white.about", "about_fallback": "Paper white with HDR on.",
      "key": "XIAOHU_HDR_PAPER_WHITE", "read_keys": ["XIAOHU_HDR_PAPER_WHITE", "VICTORY_HDR_PAPER_WHITE"],
      "kind": "choice", "default": "default", "restart_needed": true,
      "values": [
        {"id": "100", "value": "100", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "100 nits", "aliases": ["100", "100 nits"], "writes": [{"key": "XIAOHU_HDR_PAPER_WHITE", "value": "100"}]},
        {"id": "default", "value": "", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "150 nits (default)", "aliases": ["", "default", "150 nits (default)", "150"], "writes": [{"key": "XIAOHU_HDR_PAPER_WHITE", "value": ""}]},
        {"id": "200", "value": "200", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "200 nits", "aliases": ["200", "200 nits"], "writes": [{"key": "XIAOHU_HDR_PAPER_WHITE", "value": "200"}]}
      ]
    },
    {
      "id": "fps_pill", "page": "xiaohu", "section": "display",
      "section_label_key": "menu.section.display", "section_label_fallback": "DISPLAY / OVERLAYS",
      "label_key": "setting.fps_pill.label", "label_fallback": "Corner FPS Pill (1 Hz)",
      "about_key": "setting.fps_pill.about", "about_fallback": "Corner FPS pill.",
      "key": "VICTORY_FPS_LINE", "read_keys": ["VICTORY_FPS_LINE", "XIAOHU_FPS_LINE"],
      "kind": "toggle", "default": "on", "restart_needed": false,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off"], "writes": [{"key": "VICTORY_FPS_LINE", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on"], "writes": [{"key": "VICTORY_FPS_LINE", "value": "1"}]}
      ]
    },
    {
      "id": "language", "page": "xiaohu", "section": "display",
      "section_label_key": "menu.section.display", "section_label_fallback": "DISPLAY / OVERLAYS",
      "label_key": "setting.language.label", "label_fallback": "Language",
      "about_key": "setting.language.about", "about_fallback": "Display language.",
      "key": "XIAOHU_LANGUAGE", "read_keys": ["XIAOHU_LANGUAGE", "VICTORY_LANGUAGE"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id": "default", "value": "", "label_key": "menu.value.default", "label_detail_key": "menu.choice.auto", "label_detail_fallback": "Auto", "label_fallback": "Default (Auto)", "aliases": ["", "default", "auto"], "writes": [{"key": "XIAOHU_LANGUAGE", "value": ""}]},
        {"id": "en", "value": "en", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "English", "aliases": ["en"], "writes": [{"key": "XIAOHU_LANGUAGE", "value": "en"}]},
        {"id": "de", "value": "de", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Deutsch", "aliases": ["de"], "writes": [{"key": "XIAOHU_LANGUAGE", "value": "de"}]}
      ]
    },
    {
      "id": "mnk_mode", "page": "xiaohu", "section": "controls",
      "section_label_key": "menu.section.controls", "section_label_fallback": "CONTROLS / INPUT",
      "label_key": "setting.mnk_mode.label", "label_fallback": "Mouse & Keyboard",
      "about_key": "setting.mnk_mode.about", "about_fallback": "Mouse and keyboard backend.",
      "key": "VICTORY_MNK", "read_keys": ["VICTORY_MNK"],
      "kind": "choice", "default": "on", "restart_needed": true,
      "values": [
        {"id": "off", "value": "0", "label_key": "menu.choice.off", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Off", "aliases": ["0", "off"], "writes": [{"key": "VICTORY_MNK", "value": "0"}]},
        {"id": "on", "value": "1", "label_key": "menu.choice.on", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "On", "aliases": ["1", "on"], "writes": [{"key": "VICTORY_MNK", "value": "1"}]},
        {"id": "foxhound", "value": "foxhound", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "FoxHound", "aliases": ["foxhound"], "writes": [{"key": "VICTORY_MNK", "value": "foxhound"}]},
        {"id": "mapper", "value": "mapper", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Mapper", "aliases": ["mapper"], "writes": [{"key": "VICTORY_MNK", "value": "mapper"}]}
      ]
    },
    {
      "id": "mnk_preset", "page": "xiaohu", "section": "controls",
      "section_label_key": "menu.section.controls", "section_label_fallback": "CONTROLS / INPUT",
      "label_key": "setting.mnk_preset.label", "label_fallback": "M&K controls preset",
      "about_key": "setting.mnk_preset.about", "about_fallback": "Keyboard and mouse layout preset: Suggested (the default; an alternative layout many players prefer), Modern PC, or Classic PC. A layout chosen or edited in Controls is kept.",
      "key": "XIAOHU_MNK_PRESET", "read_keys": ["XIAOHU_MNK_PRESET", "VICTORY_MNK_PRESET"],
      "kind": "choice", "default": "suggested", "restart_needed": true,
      "values": [
        {"id": "suggested", "value": "", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Suggested (default)", "aliases": ["", "suggested", "Suggested (default)", "default"], "writes": [{"key": "XIAOHU_MNK_PRESET", "value": ""}]},
        {"id": "modern", "value": "modern", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Modern PC", "aliases": ["modern", "Modern PC"], "writes": [{"key": "XIAOHU_MNK_PRESET", "value": "modern"}]},
        {"id": "classic", "value": "classic", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Classic PC", "aliases": ["classic"], "writes": [{"key": "XIAOHU_MNK_PRESET", "value": "classic"}]}
      ]
    },
    {
      "id": "pad_left_sens", "page": "controller", "section": "pad_sticks",
      "section_label_key": "menu.section.pad_sticks", "section_label_fallback": "STICKS AND TRIGGERS",
      "label_key": "setting.pad_left_sens.label", "label_fallback": "Left stick: sensitivity",
      "about_key": "setting.pad_left_sens.about", "about_fallback": "How much a push of this stick counts. Over 100 % the end is reached sooner; under 100 % even a full push stays short of it. Menus and the weapon wheel follow it too. Under 100 % you may not be able to run.",
      "key": "XIAOHU_PAD_LEFT_SENS", "read_keys": ["XIAOHU_PAD_LEFT_SENS","VICTORY_PAD_LEFT_SENS"],
      "kind": "choice", "default": "100", "restart_needed": false,
      "values": [
        {"id":"50","value":"50","label_key":null,"label_detail_key":null,"label_detail_fallback":null,"label_fallback":"50 %","aliases":["50"],"writes":[{"key":"XIAOHU_PAD_LEFT_SENS","value":"50"}]},
        {"id":"100","value":"","label_key":null,"label_detail_key":null,"label_detail_fallback":null,"label_fallback":"100 %","aliases":["","100"],"writes":[{"key":"XIAOHU_PAD_LEFT_SENS","value":""}]},
        {"id":"150","value":"150","label_key":null,"label_detail_key":null,"label_detail_fallback":null,"label_fallback":"150 %","aliases":["150"],"writes":[{"key":"XIAOHU_PAD_LEFT_SENS","value":"150"}]}
      ]
    },
    {
      "id": "pad_left_curve", "page": "controller", "section": "pad_sticks",
      "section_label_key": "menu.section.pad_sticks", "section_label_fallback": "STICKS AND TRIGGERS",
      "label_key": "setting.pad_left_curve.label", "label_fallback": "Left stick: response curve",
      "about_key": "setting.pad_left_curve.about", "about_fallback": "Linear: the stick counts as far as you push it. Quadratic: small moves count less, for finer aim, and a full push stays a full push.",
      "key": "XIAOHU_PAD_LEFT_CURVE", "read_keys": ["XIAOHU_PAD_LEFT_CURVE","VICTORY_PAD_LEFT_CURVE"],
      "kind": "choice", "default": "linear", "restart_needed": false,
      "values": [
        {"id":"linear","value":"","label_key":"menu.choice.linear","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"Linear","aliases":["","linear"],"writes":[{"key":"XIAOHU_PAD_LEFT_CURVE","value":""}]},
        {"id":"quadratic","value":"quadratic","label_key":"menu.choice.quadratic","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"Quadratic","aliases":["quadratic"],"writes":[{"key":"XIAOHU_PAD_LEFT_CURVE","value":"quadratic"}]}
      ]
    },
    {
      "id": "ds_light", "page": "controller", "section": "playstation",
      "section_label_key": "menu.section.playstation", "section_label_fallback": "PLAYSTATION CONTROLLER",
      "label_key": "setting.ds_light.label", "label_fallback": "Light bar",
      "about_key": "setting.ds_light.about", "about_fallback": "The colour of the light bar of a DualSense or DualShock 4 that is read directly. From the game: the colours the game asks for, for example police red and blue. Its own: left as the controller has it.",
      "key": "XIAOHU_DS_LIGHTBAR", "read_keys": ["XIAOHU_DS_LIGHTBAR","VICTORY_DS_LIGHTBAR","VICTORY_DUALSENSE_LIGHTBAR","VICTORY_DS5_LIGHTBAR"],
      "kind": "choice", "default": "own", "restart_needed": false,
      "values": [
        {"id":"own","value":"","label_key":"menu.choice.light_own","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"Its Own","aliases":["","own"],"writes":[{"key":"XIAOHU_DS_LIGHTBAR","value":""}]},
        {"id":"game","value":"game","label_key":"menu.choice.light_game","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"From The Game","aliases":["game"],"writes":[{"key":"XIAOHU_DS_LIGHTBAR","value":"game"}]},
        {"id":"off","value":"off","label_key":"menu.choice.off","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"Off","aliases":["off"],"writes":[{"key":"XIAOHU_DS_LIGHTBAR","value":"off"}]}
      ]
    },
    {
      "id": "bind_a", "page": "controller", "section": "pad_buttons",
      "section_label_key": "menu.section.pad_buttons", "section_label_fallback": "BUTTONS",
      "label_key": "pad_bind.btn.a", "label_fallback": "A / Cross",
      "about_key": "pad_bind.row.about", "about_fallback": "What this button does in the game. Default is its own action.",
      "key": "XIAOHU_PAD_BIND_A", "read_keys": ["XIAOHU_PAD_BIND_A","VICTORY_PAD_BIND_A"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id":"default","value":"","label_key":"pad_bind.action.default","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"Default","aliases":["","default"],"writes":[{"key":"XIAOHU_PAD_BIND_A","value":""}]},
        {"id":"none","value":"none","label_key":"pad_bind.action.none","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"Nothing","aliases":["none"],"writes":[{"key":"XIAOHU_PAD_BIND_A","value":"none"}]},
        {"id":"pad:b","value":"pad:b","label_key":"pad_bind.btn.b","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"B / Circle","aliases":["pad:b"],"writes":[{"key":"XIAOHU_PAD_BIND_A","value":"pad:b"}]},
        {"id":"key:space","value":"key:space","label_key":"pad_bind.action.key","label_detail_key":null,"label_detail_fallback":"Space","label_fallback":"Key: Space","aliases":["key:space"],"writes":[{"key":"XIAOHU_PAD_BIND_A","value":"key:space"}]}
      ]
    },
    {
      "id": "bind_b", "page": "controller", "section": "pad_buttons",
      "section_label_key": "menu.section.pad_buttons", "section_label_fallback": "BUTTONS",
      "label_key": "pad_bind.btn.b", "label_fallback": "B / Circle",
      "about_key": "pad_bind.row.about", "about_fallback": "What this button does in the game. Default is its own action.",
      "key": "XIAOHU_PAD_BIND_B", "read_keys": ["XIAOHU_PAD_BIND_B","VICTORY_PAD_BIND_B"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id":"default","value":"","label_key":"pad_bind.action.default","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"Default","aliases":["","default"],"writes":[{"key":"XIAOHU_PAD_BIND_B","value":""}]},
        {"id":"none","value":"none","label_key":"pad_bind.action.none","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"Nothing","aliases":["none"],"writes":[{"key":"XIAOHU_PAD_BIND_B","value":"none"}]},
        {"id":"pad:b","value":"pad:b","label_key":"pad_bind.btn.b","label_detail_key":null,"label_detail_fallback":null,"label_fallback":"B / Circle","aliases":["pad:b"],"writes":[{"key":"XIAOHU_PAD_BIND_B","value":"pad:b"}]},
        {"id":"key:space","value":"key:space","label_key":"pad_bind.action.key","label_detail_key":null,"label_detail_fallback":"Space","label_fallback":"Key: Space","aliases":["key:space"],"writes":[{"key":"XIAOHU_PAD_BIND_B","value":"key:space"}]}
      ]
    },
    {
      "id": "gamma", "page": "picture", "section": null,
      "section_label_key": null, "section_label_fallback": null,
      "label_key": "setting.gamma.label", "label_fallback": "Gamma",
      "about_key": "setting.gamma.about", "about_fallback": "Picture gamma.",
      "key": "XIAOHU_SETTING_GAMMA", "read_keys": ["XIAOHU_SETTING_GAMMA"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id": "default", "value": "", "label_key": "menu.value.default", "label_detail_key": "menu.value.title", "label_detail_fallback": "Title", "label_fallback": "Default (Title)", "aliases": ["", "default"], "writes": [{"key": "XIAOHU_SETTING_GAMMA", "value": ""}]},
        {"id": "15", "value": "15", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "15", "aliases": ["15"], "writes": [{"key": "XIAOHU_SETTING_GAMMA", "value": "15"}]},
        {"id": "18", "value": "18", "label_key": null, "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "18", "aliases": ["18"], "writes": [{"key": "XIAOHU_SETTING_GAMMA", "value": "18"}]}
      ]
    },
    {
      "id": "water_quality", "page": "untested", "section": null,
      "section_label_key": null, "section_label_fallback": null,
      "label_key": "setting.water_quality.label", "label_fallback": "Water quality",
      "about_key": "setting.water_quality.about", "about_fallback": "Quality of water.",
      "key": "XIAOHU_SETTING_WATER_QUALITY", "read_keys": ["XIAOHU_SETTING_WATER_QUALITY"],
      "kind": "choice", "default": "default", "restart_needed": false,
      "values": [
        {"id": "default", "value": "", "label_key": "menu.value.default", "label_detail_key": "menu.value.title", "label_detail_fallback": "Title", "label_fallback": "Default (Title)", "aliases": ["", "default"], "writes": [{"key": "XIAOHU_SETTING_WATER_QUALITY", "value": ""}]},
        {"id": "low", "value": "low", "label_key": "menu.choice.low", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "Low", "aliases": ["low"], "writes": [{"key": "XIAOHU_SETTING_WATER_QUALITY", "value": "low"}]},
        {"id": "high", "value": "high", "label_key": "menu.choice.high", "label_detail_key": null, "label_detail_fallback": null, "label_fallback": "High", "aliases": ["high"], "writes": [{"key": "XIAOHU_SETTING_WATER_QUALITY", "value": "high"}]}
      ]
    }
  ]
}
'@
    return $raw.Replace('@@BRAND@@', $brand)
}

# ---- Native mods management (matches apps\xiaohu\src\mods.rs load_mods) -----------------------------------------

function Get-LoadModsEnabled([string]$SettingsPath) {
    try {
        $entries = Read-SettingsFile $SettingsPath
        $map = Get-EntriesKeyMap $entries
        if ($map.ContainsKey('XIAOHU_NO_MODS') -and "$($map['XIAOHU_NO_MODS'])".Trim() -eq '1') {
            return $false
        }
    } catch { }
    return $true
}

function Set-LoadModsEnabled([string]$SettingsPath, [bool]$Enabled) {
    if ($script:ReadOnlyMode) { throw 'refusing to write XIAOHU_NO_MODS in read-only snapshot mode' }
    $entries = Read-SettingsFile $SettingsPath
    $val = if ($Enabled) { '' } else { '1' }
    [void](Set-SettingEntry $entries 'XIAOHU_NO_MODS' $val)
    Write-SettingsFile $SettingsPath $entries
}

function Format-ModSize([int64]$Bytes) {
    $inv = [Globalization.CultureInfo]::InvariantCulture
    if ($Bytes -lt 1024) { return "$Bytes B" }
    if ($Bytes -lt 1048576) { return (($Bytes / 1024.0).ToString('0.#', $inv) + ' KB') }
    return (($Bytes / 1048576.0).ToString('0.##', $inv) + ' MB')
}

# Exact folder search order of apps\xiaohu\src\mods.rs load_mods:
#   1. <folder above exe's folder>\mods
#   2. <exe folder>\mods
#   3. release folder's own mods (two above target\release; the folder with PLAY_FRAMEGEN.cmd)
#   4. <LocalAppData>\victory\mods
#   5. <LocalAppData>\xiaohu\mods
# Injectable via RepoRoot / ExePath / LocalAppData so tests never touch the owner's real folders.
function Get-ModSearchFolders([string]$RepoRoot, [string]$ExePath = '', [string]$LocalAppData = '') {
    $raw = New-Object System.Collections.ArrayList
    $repoNorm = if ($RepoRoot) { [IO.Path]::GetFullPath($RepoRoot).TrimEnd('\') } else { '' }
    $releaseMods = if ($repoNorm) { Join-Path $repoNorm 'mods' } else { '' }

    $effectiveExe = if ($ExePath -and "$ExePath".Trim()) { "$ExePath".Trim() }
        elseif ($repoNorm) { Join-Path $repoNorm 'target\release\victory.exe' }
        else { '' }

    if ($effectiveExe) {
        $binDir = [IO.Path]::GetDirectoryName($effectiveExe)
        if ($binDir) {
            $parentDir = [IO.Path]::GetDirectoryName($binDir)
            if ($parentDir) {
                [void]$raw.Add((Join-Path $parentDir 'mods'))
            }
            [void]$raw.Add((Join-Path $binDir 'mods'))
            $normBin = $binDir.TrimEnd('\', '/')
            if ($normBin -match '(?i)(?:^|[\\/])target[\\/]release$' -and $parentDir) {
                $topDir = [IO.Path]::GetDirectoryName($parentDir)
                if ($topDir) {
                    [void]$raw.Add((Join-Path $topDir 'mods'))
                }
            }
        }
    }
    if ($releaseMods) {
        [void]$raw.Add($releaseMods)
    }
    $localNorm = if ($LocalAppData -and "$LocalAppData".Trim()) { [IO.Path]::GetFullPath("$LocalAppData".Trim()).TrimEnd('\') } else { '' }
    if ($localNorm) {
        [void]$raw.Add((Join-Path $localNorm 'victory\mods'))
        [void]$raw.Add((Join-Path $localNorm 'xiaohu\mods'))
    }

    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    $out = New-Object System.Collections.ArrayList
    $prio = 0
    foreach ($cand in $raw) {
        if (-not $cand) { continue }
        $full = [IO.Path]::GetFullPath($cand).TrimEnd('\')
        if (-not $seen.Add($full)) { continue }
        $prio++
        $label = $full
        if ($releaseMods -and $full.Equals([IO.Path]::GetFullPath($releaseMods).TrimEnd('\'), [StringComparison]::OrdinalIgnoreCase)) {
            $label = 'Launcher folder (mods\)'
        } elseif ($localNorm -and $full.Equals((Join-Path $localNorm 'victory\mods'), [StringComparison]::OrdinalIgnoreCase)) {
            $label = '%LOCALAPPDATA%\victory\mods'
        } elseif ($localNorm -and $full.Equals((Join-Path $localNorm 'xiaohu\mods'), [StringComparison]::OrdinalIgnoreCase)) {
            $label = '%LOCALAPPDATA%\xiaohu\mods'
        } elseif ($repoNorm -and $full.StartsWith(($repoNorm + '\'), [StringComparison]::OrdinalIgnoreCase)) {
            $label = $full.Substring($repoNorm.Length + 1)
        }
        [void]$out.Add([pscustomobject]@{
            Priority = $prio
            Label    = $label
            Path     = $full
        })
    }
    return @($out)
}

# Lists top-level .dll, .asi, .dll.off, and .asi.off files across all search folders in loader priority order.
# Marks active files whose filename already appeared in an earlier folder as 'shadowed'.
function Get-ModEntries($SearchFolders) {
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $seenActive = New-Object 'System.Collections.Generic.Dictionary[string,string]' ([StringComparer]::OrdinalIgnoreCase)
    $rows = New-Object System.Collections.ArrayList
    foreach ($folder in @($SearchFolders)) {
        if (-not $folder -or -not $folder.Path) { continue }
        if (-not (Test-Path -LiteralPath $folder.Path -PathType Container)) { continue }
        $files = @(Get-ChildItem -LiteralPath $folder.Path -File -ErrorAction SilentlyContinue | Sort-Object { $_.Name.ToLowerInvariant() }, Name)
        foreach ($fi in $files) {
            $name = $fi.Name
            $isActive = $name -match '(?i)\.(dll|asi)$'
            $isOff = (-not $isActive) -and ($name -match '(?i)\.(dll|asi)\.off$')
            if (-not $isActive -and -not $isOff) { continue }
            $state = 'on'
            $shadowedBy = ''
            if ($isOff) {
                $state = 'off'
            } else {
                $key = $name.ToLowerInvariant()
                if ($seenActive.ContainsKey($key)) {
                    $state = 'shadowed'
                    $shadowedBy = $seenActive[$key]
                } else {
                    $seenActive[$key] = [string]$folder.Label
                }
            }
            [void]$rows.Add([pscustomobject]@{
                FileName     = $name
                FullPath     = $fi.FullName
                FolderPath   = [string]$folder.Path
                FolderLabel  = [string]$folder.Label
                Priority     = [int]$folder.Priority
                SizeBytes    = [int64]$fi.Length
                SizeText     = (Format-ModSize ([int64]$fi.Length))
                LastWriteUtc = $fi.LastWriteTimeUtc
                DateText     = $fi.LastWriteTime.ToString('yyyy-MM-dd HH:mm', $inv)
                State        = $state
                ShadowedBy   = $shadowedBy
            })
        }
    }
    return @($rows)
}

function Get-UniqueArchivePath([string]$DestPath) {
    if (-not (Test-Path -LiteralPath $DestPath)) { return $DestPath }
    $dir = [IO.Path]::GetDirectoryName($DestPath)
    $name = [IO.Path]::GetFileName($DestPath)
    $stem = [IO.Path]::GetFileNameWithoutExtension($name)
    $ext = [IO.Path]::GetExtension($name)
    for ($n = 2; $n -lt 10000; $n++) {
        $cand = Join-Path $dir "$stem-$n$ext"
        if (-not (Test-Path -LiteralPath $cand)) { return $cand }
    }
    return Join-Path $dir ("$stem-" + [guid]::NewGuid().ToString('N').Substring(0, 8) + $ext)
}

# Switches a mod off by renaming X.asi / X.dll -> X.asi.off / X.dll.off (which mods.rs ignores without Rust changes),
# and back on by stripping .off. Never overwrites an existing sibling file.
function Set-ModFileEnabled([string]$ModPath, [bool]$Enable) {
    if ($script:ReadOnlyMode) { throw 'refusing to rename mod file in read-only snapshot mode' }
    if (-not $ModPath -or -not (Test-Path -LiteralPath $ModPath -PathType Leaf)) {
        return @{ Ok = $false; NewPath = ''; Error = 'Mod file was not found.' }
    }
    $dir = [IO.Path]::GetDirectoryName($ModPath)
    $name = [IO.Path]::GetFileName($ModPath)
    if ($Enable) {
        if ($name -notmatch '(?i)\.(dll|asi)\.off$') {
            return @{ Ok = $false; NewPath = ''; Error = "$name is not a switched-off (.off) mod file." }
        }
        $newName = $name.Substring(0, $name.Length - 4)
        $newPath = Join-Path $dir $newName
        if (Test-Path -LiteralPath $newPath) {
            return @{ Ok = $false; NewPath = ''; Error = "Cannot switch on $name`: $newName already exists in this folder." }
        }
        [IO.File]::Move($ModPath, $newPath)
        return @{ Ok = $true; NewPath = $newPath; Error = '' }
    } else {
        if ($name -notmatch '(?i)\.(dll|asi)$') {
            return @{ Ok = $false; NewPath = ''; Error = "$name is not an active .dll or .asi mod file." }
        }
        $newName = "$name.off"
        $newPath = Join-Path $dir $newName
        if (Test-Path -LiteralPath $newPath) {
            return @{ Ok = $false; NewPath = ''; Error = "Cannot switch off $name`: $newName already exists in this folder." }
        }
        [IO.File]::Move($ModPath, $newPath)
        return @{ Ok = $true; NewPath = $newPath; Error = '' }
    }
}

# Moves only this single mod file to <its mods folder>\removed-<date>\, never deletes anything.
function Remove-ModFile([string]$ModPath, [string]$DateStamp = '') {
    if ($script:ReadOnlyMode) { throw 'refusing to move mod file in read-only snapshot mode' }
    if (-not $ModPath -or -not (Test-Path -LiteralPath $ModPath -PathType Leaf)) {
        return @{ Ok = $false; MovedTo = ''; RemovedDir = ''; Error = 'Mod file was not found.' }
    }
    $dir = [IO.Path]::GetDirectoryName($ModPath)
    $name = [IO.Path]::GetFileName($ModPath)
    if ($name -notmatch '(?i)\.(dll|asi)(\.off)?$') {
        return @{ Ok = $false; MovedTo = ''; RemovedDir = ''; Error = "Refusing to move non-mod file '$name'." }
    }
    $stamp = if ($DateStamp) { $DateStamp } else { (Get-Date).ToString('yyyy-MM-dd', [Globalization.CultureInfo]::InvariantCulture) }
    $removedDir = Join-Path $dir "removed-$stamp"
    New-Item -ItemType Directory -Force -Path $removedDir | Out-Null
    $dest = Get-UniqueArchivePath (Join-Path $removedDir $name)
    [IO.File]::Move($ModPath, $dest)
    return @{ Ok = $true; MovedTo = $dest; RemovedDir = $removedDir; Error = '' }
}

function Test-ZipEntrySafe([string]$EntryFullName) {
    if ([string]::IsNullOrWhiteSpace($EntryFullName)) { return $false }
    if ($EntryFullName.IndexOf([char]0) -ge 0) { return $false }
    if ($EntryFullName.StartsWith('/') -or $EntryFullName.StartsWith('\')) { return $false }
    if ($EntryFullName.IndexOf(':') -ge 0) { return $false }
    foreach ($seg in ($EntryFullName -split '[/\\]')) {
        if ($seg -eq '..') { return $false }
    }
    return $true
}

function Move-ModFileToReplaced([string]$ExistingFile, [string]$TargetModsDir, [string]$RelPath, [string]$DateStamp) {
    $repRoot = Join-Path $TargetModsDir "replaced-$DateStamp"
    $repDest = Get-UniqueArchivePath (Join-Path $repRoot $RelPath)
    $repParent = [IO.Path]::GetDirectoryName($repDest)
    if ($repParent) { New-Item -ItemType Directory -Force -Path $repParent | Out-Null }
    [IO.File]::Move($ExistingFile, $repDest)
    return $repDest
}

# Installs a .dll, .asi, or .zip mod into $TargetModsDir (release folder's mods\, created if missing).
# Zip rules:
#   - Refuses path traversal (..), absolute paths, drive letters, or colons in ANY entry before extracting anything.
#   - Never installs anything from a bin\ folder and never runs any script or installer.
#   - If zip has a top-level mods\ folder, installs its content (files and subfolders, keeping names).
#   - Otherwise installs top-level .dll/.asi files and the folders beside them (except bin\).
#   - Never overwrites an existing file without moving the old file to mods\replaced-<date>\ first.
function Install-ModFromPath([string]$SourcePath, [string]$TargetModsDir, [string]$DateStamp = '') {
    if ($script:ReadOnlyMode) { throw 'refusing to install mod in read-only snapshot mode' }
    if (-not $SourcePath -or -not (Test-Path -LiteralPath $SourcePath -PathType Leaf)) {
        return @{ Ok = $false; Installed = @(); Replaced = @(); Skipped = @(); Note = ''; Error = 'Selected file was not found.' }
    }
    if (-not $TargetModsDir) {
        return @{ Ok = $false; Installed = @(); Replaced = @(); Skipped = @(); Note = ''; Error = 'Target mods folder is not set.' }
    }
    $stamp = if ($DateStamp) { $DateStamp } else { (Get-Date).ToString('yyyy-MM-dd', [Globalization.CultureInfo]::InvariantCulture) }
    $ext = [IO.Path]::GetExtension($SourcePath).ToLowerInvariant()

    if ($ext -eq '.dll' -or $ext -eq '.asi') {
        New-Item -ItemType Directory -Force -Path $TargetModsDir | Out-Null
        $leaf = [IO.Path]::GetFileName($SourcePath)
        $dest = Join-Path $TargetModsDir $leaf
        if (([IO.Path]::GetFullPath($SourcePath)).Equals([IO.Path]::GetFullPath($dest), [StringComparison]::OrdinalIgnoreCase)) {
            return @{ Ok = $true; Installed = @(); Replaced = @(); Skipped = @($leaf); Note = "$leaf is already in the mods folder."; Error = '' }
        }
        $replaced = @()
        if (Test-Path -LiteralPath $dest -PathType Leaf) {
            $replaced += (Move-ModFileToReplaced $dest $TargetModsDir $leaf $stamp)
        }
        [IO.File]::Copy($SourcePath, $dest, $false)
        $note = if ($replaced.Count) { "Installed $leaf (kept previous copy in replaced-$stamp)." } else { "Installed $leaf." }
        return @{ Ok = $true; Installed = @($leaf); Replaced = $replaced; Skipped = @(); Note = $note; Error = '' }
    }

    if ($ext -ne '.zip') {
        return @{ Ok = $false; Installed = @(); Replaced = @(); Skipped = @(); Note = ''; Error = "Unsupported file type '$ext'. Pick a .dll, .asi, or .zip file." }
    }

    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = $null
    try {
        $zip = [System.IO.Compression.ZipFile]::OpenRead($SourcePath)
        $allFiles = New-Object System.Collections.ArrayList
        foreach ($entry in $zip.Entries) {
            $rawName = [string]$entry.FullName
            if (-not (Test-ZipEntrySafe $rawName)) {
                return @{ Ok = $false; Installed = @(); Replaced = @(); Skipped = @(); Note = ''; Error = "Refused zip: unsafe entry path '$rawName' (path traversal, absolute path, or drive letter is not allowed)." }
            }
            $isDir = $rawName.EndsWith('/') -or $rawName.EndsWith('\') -or ($entry.Name -eq '' -and $entry.Length -eq 0)
            if ($isDir) { continue }
            $segs = @($rawName -split '[/\\]' | Where-Object { $_ -and $_ -ne '.' })
            if ($segs.Count -eq 0) { continue }
            [void]$allFiles.Add([pscustomobject]@{ Entry = $entry; Segments = $segs })
        }

        # One folder around everything (MyMod-1.2\mods\x.asi): left out, as if the zip had been made inside it.
        $inside = @($allFiles | Where-Object { $_.Segments[0] -ine '__MACOSX' })
        $outer = @($inside | ForEach-Object { $_.Segments[0].ToLowerInvariant() } | Select-Object -Unique)
        if ($outer.Count -eq 1 -and $outer[0] -notin 'mods', 'bin' -and @($inside | Where-Object { $_.Segments.Count -lt 2 }).Count -eq 0) {
            foreach ($item in $inside) { $item.Segments = @($item.Segments[1..($item.Segments.Count - 1)]) }
        }

        $hasTopMods = (@($allFiles | Where-Object { $_.Segments.Count -ge 2 -and $_.Segments[0] -ieq 'mods' })).Count -gt 0
        $toInstall = New-Object System.Collections.ArrayList
        $skipped = New-Object System.Collections.ArrayList

        foreach ($item in $allFiles) {
            $segs = $item.Segments
            $dirSegs = if ($segs.Count -gt 1) { @($segs[0..($segs.Count - 2)]) } else { @() }
            if (@($dirSegs | Where-Object { $_ -ieq 'bin' }).Count -gt 0) {
                [void]$skipped.Add(($segs -join '\'))
                continue
            }
            if ($hasTopMods) {
                if ($segs.Count -ge 2 -and $segs[0] -ieq 'mods') {
                    $relSegs = @($segs[1..($segs.Count - 1)])
                    [void]$toInstall.Add([pscustomobject]@{
                        Entry    = $item.Entry
                        RelPath  = ($relSegs -join '\')
                        TopLevel = ($relSegs.Count -eq 1)
                    })
                } else {
                    [void]$skipped.Add(($segs -join '\'))
                }
            } else {
                if ($segs.Count -eq 1) {
                    if ($segs[0] -match '(?i)\.(dll|asi)$') {
                        [void]$toInstall.Add([pscustomobject]@{
                            Entry    = $item.Entry
                            RelPath  = $segs[0]
                            TopLevel = $true
                        })
                    } else {
                        [void]$skipped.Add($segs[0])
                    }
                } else {
                    if ($segs[0] -ieq '__MACOSX') {
                        [void]$skipped.Add(($segs -join '\'))
                        continue
                    }
                    [void]$toInstall.Add([pscustomobject]@{
                        Entry    = $item.Entry
                        RelPath  = ($segs -join '\')
                        TopLevel = $false
                    })
                }
            }
        }

        $hasModBinary = (@($toInstall | Where-Object { $_.TopLevel -and $_.RelPath -match '(?i)\.(dll|asi)$' })).Count -gt 0
        if (-not $hasModBinary) {
            return @{ Ok = $false; Installed = @(); Replaced = @(); Skipped = @($skipped); Note = ''; Error = 'No .dll or .asi mod files found in this zip (expected a top-level mods\ folder or top-level .dll/.asi files; bin\ folders are ignored).' }
        }

        $rootFull = [IO.Path]::GetFullPath($TargetModsDir).TrimEnd('\') + '\'
        foreach ($plan in $toInstall) {
            $destCheck = [IO.Path]::GetFullPath((Join-Path $TargetModsDir $plan.RelPath))
            if (-not $destCheck.StartsWith($rootFull, [StringComparison]::OrdinalIgnoreCase)) {
                return @{ Ok = $false; Installed = @(); Replaced = @(); Skipped = @(); Note = ''; Error = "Refused zip: entry resolves outside mods folder ('$($plan.RelPath)')." }
            }
        }

        New-Item -ItemType Directory -Force -Path $TargetModsDir | Out-Null
        $installed = New-Object System.Collections.ArrayList
        $replaced = New-Object System.Collections.ArrayList
        foreach ($plan in $toInstall) {
            $destFull = [IO.Path]::GetFullPath((Join-Path $TargetModsDir $plan.RelPath))
            $destParent = [IO.Path]::GetDirectoryName($destFull)
            if ($destParent) { New-Item -ItemType Directory -Force -Path $destParent | Out-Null }
            if (Test-Path -LiteralPath $destFull -PathType Leaf) {
                [void]$replaced.Add((Move-ModFileToReplaced $destFull $TargetModsDir $plan.RelPath $stamp))
            }
            $inStream = $plan.Entry.Open()
            try {
                $outStream = [IO.File]::Open($destFull, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
                try {
                    $inStream.CopyTo($outStream)
                } finally {
                    $outStream.Dispose()
                }
            } finally {
                $inStream.Dispose()
            }
            [void]$installed.Add($plan.RelPath)
        }
        $repNote = if ($replaced.Count) { " (kept $($replaced.Count) previous file(s) in replaced-$stamp)" } else { '' }
        return @{ Ok = $true; Installed = @($installed); Replaced = @($replaced); Skipped = @($skipped); Note = "Installed $($installed.Count) file(s) from $([IO.Path]::GetFileName($SourcePath))$repNote."; Error = '' }
    } catch {
        return @{ Ok = $false; Installed = @(); Replaced = @(); Skipped = @(); Note = ''; Error = "Could not install zip: $($_.Exception.Message)" }
    } finally {
        if ($null -ne $zip) { $zip.Dispose() }
    }
}

# The words for a mod the virus scanner blocks where no locales\*.json can be read: those of locales\en.json.
$ModVirusEnglish = 'Windows error {0}: the virus scanner blocks this file. If you trust the mod, allow the mods folder in the scanner and start the game again.'

# $Messages: the words of the player's language (Read-LocaleCatalog), for the texts that have any.
function Format-ModLoadError([int]$Code, [hashtable]$Messages = @{}) {
    switch ($Code) {
        { $_ -in 225, 226 } { return (Resolve-LocaleText $Messages 'launcher.mods.virus' $ModVirusEnglish).Replace('{0}', "$Code") }
        126 { return 'Windows error 126: a DLL this mod needs is missing on this PC. Put every DLL that came with the mod beside it in the mods folder, and look on its page for what else it wants (often the Microsoft Visual C++ runtime).' }
        193 { return 'Windows error 193: not a 64-bit Windows program.' }
        5   { return 'Windows error 5: blocked (check antivirus).' }
        default { return "Windows error $Code." }
    }
}

function Find-LatestRunLog([string]$LocalAppData = '', [switch]$CheckEnvLog) {
    $c = @()
    if ($CheckEnvLog) {
        foreach ($envLog in @($env:VICTORY_LOG_FILE, $env:XIAOHU_LOG_FILE)) {
            try { if ($envLog -and (Test-Path -LiteralPath $envLog -PathType Leaf)) { $c += Get-Item -LiteralPath $envLog } } catch { }
        }
    }
    $dirs = if (Get-Command Get-XiaohuLogSearchDirs -ErrorAction SilentlyContinue) {
        @(Get-XiaohuLogSearchDirs $LocalAppData ([bool]$CheckEnvLog))
    } else {
        $d0 = @()
        if ($LocalAppData) {
            $d0 += (Join-Path $LocalAppData 'victory\logs')
            $d0 += (Join-Path $LocalAppData 'xiaohu\logs')
        }
        if ($CheckEnvLog) {
            if ($env:VICTORY_HOME) { $d0 += (Join-Path $env:VICTORY_HOME 'logs') }
            if ($env:XIAOHU_HOME) { $d0 += (Join-Path $env:XIAOHU_HOME 'logs') }
        }
        @($d0 | Select-Object -Unique)
    }
    foreach ($d in $dirs) {
        try { if ($d -and (Test-Path -LiteralPath $d -PathType Container)) { $c += @(Get-ChildItem -LiteralPath $d -Filter *.log -File -ErrorAction SilentlyContinue | Where-Object { $_.Name -notlike 'shader-build-*.log' -and $_.Name -notlike 'launcher-*.log' }) } } catch { }
    }
    $newest = $c | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($newest) { return $newest.FullName }
    return ''
}

function Read-ModFailuresFromLog([string]$LogPath) {
    $out = @{ LogPath = $LogPath; LogName = ''; Failures = @() }
    if (-not $LogPath -or -not (Test-Path -LiteralPath $LogPath -PathType Leaf)) { return $out }
    $out.LogName = [IO.Path]::GetFileName($LogPath)
    $list = New-Object System.Collections.ArrayList
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    $ansi = [regex]'\x1b\[[0-9;]*m'
    $fs = $null; $rd = $null
    try {
        $fs = New-Object IO.FileStream($LogPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
        $rd = New-Object IO.StreamReader($fs, [Text.Encoding]::UTF8)
        while ($null -ne ($raw = $rd.ReadLine())) {
            if ($raw.IndexOf('mod failed to load', [StringComparison]::OrdinalIgnoreCase) -lt 0) { continue }
            $line = if ($raw.IndexOf([char]27) -ge 0) { $ansi.Replace($raw, '') } else { $raw }
            $code = 0
            if ($line -match '\berror=(\d+)') { $code = [int]$Matches[1] }
            $filePath = ''
            if ($line -match '\bpath="([^"]+)"') {
                $filePath = $Matches[1].Trim()
            } elseif ($line -match '\bpath=(.+?)(?=\s+error=\d+|\s+mod failed to load\s*$|$)') {
                $filePath = $Matches[1].Trim()
            }
            $modName = ''
            if ($line -match '\bmod_name="([^"]+)"') {
                $modName = $Matches[1].Trim()
            } elseif ($line -match '\bmod_name=(.+?)(?=\s+path=|\s+error=\d+|\s+mod failed to load\s*$|$)') {
                $modName = $Matches[1].Trim()
            }
            $leaf = if ($filePath) { ($filePath -split '[\\/]')[-1] } elseif ($modName) { $modName } else { 'unknown mod' }
            $sig = "$leaf|$code"
            if ($seen.Add($sig)) {
                [void]$list.Add([pscustomobject]@{
                    FileName    = $leaf
                    ErrorCode   = $code
                    Explanation = (Format-ModLoadError $code)
                })
            }
        }
    } catch { } finally {
        if ($null -ne $rd) { $rd.Dispose() } elseif ($null -ne $fs) { $fs.Dispose() }
    }
    $out.Failures = @($list)
    return $out
}

# Headless self-test: never creates or shows a window and never starts a console program.
# Read-only last-write stamp snapshot of real settings files (real USERPROFILE\AppData\Local\victory
# plus the repo's real launcher/settings paths). Never creates, opens, or modifies any file.
function Get-RealSettingsWatchStamps([string]$RepoDir) {
    $stamps = [ordered]@{}
    $paths = New-Object System.Collections.Generic.List[string]
    foreach ($rf in @('victory-settings.txt', 'launcher.ini', 'game_dir.txt', 'victory-report.txt')) {
        if ($RepoDir) { $paths.Add((Join-Path $RepoDir $rf)) }
    }
    $realProfile = if ($env:USERPROFILE) { Join-Path $env:USERPROFILE 'AppData\Local\victory' } else { '' }
    if ($realProfile) {
        foreach ($pf in @('victory-settings.txt', 'bindings.ini', 'controls.txt', 'controls.custom.bak.ini', 'menu-restarted.txt', 'logs\launcher-error.txt')) {
            $paths.Add((Join-Path $realProfile $pf))
        }
        $dataDir = Join-Path $realProfile 'data'
        if (Test-Path -LiteralPath $dataDir -PathType Container) {
            foreach ($fi in @(Get-ChildItem -LiteralPath $dataDir -Recurse -Filter 'settings.ini' -File -ErrorAction SilentlyContinue)) {
                $paths.Add($fi.FullName)
            }
        }
    }
    foreach ($p in ($paths | Select-Object -Unique)) {
        if (Test-Path -LiteralPath $p -PathType Leaf) {
            $fi = Get-Item -LiteralPath $p -ErrorAction SilentlyContinue
            $stamps[$p] = if ($fi) { "$($fi.LastWriteTimeUtc.Ticks)/$($fi.Length)" } else { 'missing' }
        } else {
            $stamps[$p] = 'missing'
        }
    }
    return $stamps
}

function Compare-RealSettingsWatchStamps($Before, $After) {
    $diffs = New-Object System.Collections.Generic.List[string]
    $allKeys = @($Before.Keys) + @($After.Keys) | Select-Object -Unique
    foreach ($k in $allKeys) {
        $b = if ($Before.Contains($k)) { $Before[$k] } else { 'missing' }
        $a = if ($After.Contains($k)) { $After[$k] } else { 'missing' }
        if ($b -cne $a) {
            $diffs.Add("$k (before=$b, after=$a)")
        }
    }
    return , $diffs
}

# ---- Automatic updates (ask, verify Ed25519 signature, update in place) ----------------------------------------

function ConvertTo-UpdateSemVer([string]$Raw) {
    if (-not $Raw) { return $null }
    $t = "$Raw".Trim()
    if ($t -match '^[vV](.+)$') { $t = $Matches[1].Trim() }
    if ($t -match '^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$') {
        $maj = [int]$Matches[1]
        $min = [int]$Matches[2]
        $pat = [int]$Matches[3]
        $pre = if ($Matches[4]) { [string]$Matches[4] } else { '' }
        $norm = "$maj.$min.$pat" + $(if ($pre) { "-$pre" } else { '' })
        return @{
            Major = $maj
            Minor = $min
            Patch = $pat
            Pre   = $pre
            Text  = $norm
            Tag   = "v$norm"
        }
    }
    return $null
}

# Returns 1 when RemoteTag > LocalVersion, 0 when equal, -1 when RemoteTag < LocalVersion, $null if invalid.
function Compare-UpdateVersion([string]$LocalVersion, [string]$RemoteTag) {
    $a = ConvertTo-UpdateSemVer $LocalVersion
    $b = ConvertTo-UpdateSemVer $RemoteTag
    if ($null -eq $a -or $null -eq $b) { return $null }
    if ($b.Major -ne $a.Major) { return $(if ($b.Major -gt $a.Major) { 1 } else { -1 }) }
    if ($b.Minor -ne $a.Minor) { return $(if ($b.Minor -gt $a.Minor) { 1 } else { -1 }) }
    if ($b.Patch -ne $a.Patch) { return $(if ($b.Patch -gt $a.Patch) { 1 } else { -1 }) }
    if ($a.Pre -ceq $b.Pre) { return 0 }
    if (-not $b.Pre -and $a.Pre) { return 1 }
    if ($b.Pre -and -not $a.Pre) { return -1 }
    $cmp = [StringComparer]::OrdinalIgnoreCase.Compare($b.Pre, $a.Pre)
    if ($cmp -gt 0) { return 1 }
    if ($cmp -lt 0) { return -1 }
    return 0
}

function Test-ShouldAutoCheckUpdate([hashtable]$Ini, [DateTime]$NowUtc = ([DateTime]::UtcNow)) {
    if ($null -eq $Ini -or -not $Ini.ContainsKey($UpdateCheckIniKey)) { return $true }
    $raw = [string]$Ini[$UpdateCheckIniKey]
    if (-not $raw -or -not $raw.Trim()) { return $true }
    $last = [DateTime]::MinValue
    $styles = [Globalization.DateTimeStyles]::AdjustToUniversal -bor [Globalization.DateTimeStyles]::AssumeUniversal
    if (-not [DateTime]::TryParse($raw.Trim(), [Globalization.CultureInfo]::InvariantCulture, $styles, [ref]$last)) {
        return $true
    }
    $now = $NowUtc.ToUniversalTime()
    if ($last -gt $now.AddHours(1)) { return $true }
    return (($now - $last).TotalHours -ge $UpdateCheckIntervalHours)
}

function Set-LastUpdateCheckUtc([string]$Dir, [DateTime]$Utc = ([DateTime]::UtcNow)) {
    $h = Read-LauncherIni $Dir
    $h[$UpdateCheckIniKey] = $Utc.ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ', [Globalization.CultureInfo]::InvariantCulture)
    Write-LauncherIni $Dir $h
    return $h[$UpdateCheckIniKey]
}

function Select-ReleaseUpdateAssets($ReleaseObj) {
    if ($null -eq $ReleaseObj) { return @{ Ok = $false; Error = 'Empty release data.' } }
    $tag = if ($ReleaseObj.tag_name) { [string]$ReleaseObj.tag_name } else { '' }
    $sv = ConvertTo-UpdateSemVer $tag
    if ($null -eq $sv) { return @{ Ok = $false; Error = "Unreadable release version tag '$tag'." } }
    $notesUrl = if ($ReleaseObj.html_url -and ([string]$ReleaseObj.html_url) -match '^https://github\.com/') {
        [string]$ReleaseObj.html_url
    } else {
        $UpdateReleasesPageUrl
    }
    $assets = @()
    if ($ReleaseObj.assets) { $assets = @($ReleaseObj.assets) }
    $zips = @($assets | Where-Object { $_.name -and ([string]$_.name).EndsWith('.zip', [StringComparison]::OrdinalIgnoreCase) })
    $zipAsset = $zips | Where-Object { ([string]$_.name) -match '^Xiaohu.*\.zip$' } | Select-Object -First 1
    if ($null -eq $zipAsset) { $zipAsset = $zips | Select-Object -First 1 }
    $sigAsset = $null
    if ($null -ne $zipAsset) {
        $wantSig = "$([string]$zipAsset.name).sig"
        $sigAsset = $assets | Where-Object { $_.name -and ([string]$_.name) -ieq $wantSig } | Select-Object -First 1
    }
    $zipUrl = if ($zipAsset -and $zipAsset.browser_download_url) { [string]$zipAsset.browser_download_url } else { '' }
    $sigUrl = if ($sigAsset -and $sigAsset.browser_download_url) { [string]$sigAsset.browser_download_url } else { '' }
    $zipSize = if ($zipAsset -and $null -ne $zipAsset.size) { [int64]$zipAsset.size } else { [int64]0 }
    $hasValidUrls = ($zipUrl -match '^https://') -and ($sigUrl -match '^https://')
    return @{
        Ok           = $true
        Tag          = $tag
        Version      = $sv.Text
        BannerText   = "Xiaohu v$($sv.Text) is out"
        NotesUrl     = $notesUrl
        HasAssets    = ($null -ne $zipAsset -and $null -ne $sigAsset -and $hasValidUrls)
        ZipName      = if ($zipAsset) { [string]$zipAsset.name } else { '' }
        ZipUrl       = $zipUrl
        ZipSize      = $zipSize
        SigName      = if ($sigAsset) { [string]$sigAsset.name } else { '' }
        SigUrl       = $sigUrl
        MissingError = if ($null -eq $zipAsset) {
            'This release has no .zip package attached.'
        } elseif ($null -eq $sigAsset) {
            "This release is missing its signature file ($($zipAsset.name).sig)."
        } elseif (-not $hasValidUrls) {
            'Release download links must use HTTPS.'
        } else { '' }
    }
}

function Invoke-UpdateHttpGetText {
    param(
        [Parameter(Mandatory)][string]$Url,
        [string]$UserAgent = $UpdateUserAgent,
        [int]$TimeoutMs = 15000,
        [scriptblock]$HttpGet = $null
    )
    $headers = @{ 'User-Agent' = $UserAgent; 'Accept' = 'application/vnd.github+json' }
    if ($null -ne $HttpGet) {
        try {
            $res = & $HttpGet $Url $headers $TimeoutMs
            if ($res -is [hashtable]) { return $res }
            return @{ Ok = $true; StatusCode = 200; Body = [string]$res; Offline = $false; Error = '' }
        } catch {
            return @{ Ok = $false; StatusCode = 0; Body = ''; Offline = $true; Error = "Offline or unable to reach GitHub: $($_.Exception.Message)" }
        }
    }
    try {
        try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch { }
        $req = [System.Net.HttpWebRequest]::Create($Url)
        $req.Method = 'GET'
        $req.UserAgent = $UserAgent
        $req.Accept = 'application/vnd.github+json'
        $req.Timeout = $TimeoutMs
        $req.ReadWriteTimeout = $TimeoutMs
        $req.AllowAutoRedirect = $true
        # A proxy that asks for the Windows sign-in gets it, as the browser gives it.
        try { if ($req.Proxy) { $req.Proxy.Credentials = [Net.CredentialCache]::DefaultNetworkCredentials } } catch { }
        $resp = $req.GetResponse()
        try {
            $code = [int]$resp.StatusCode
            $sr = New-Object System.IO.StreamReader($resp.GetResponseStream(), [Text.Encoding]::UTF8)
            try { $body = $sr.ReadToEnd() } finally { $sr.Dispose() }
            return @{ Ok = ($code -ge 200 -and $code -lt 300); StatusCode = $code; Body = $body; Offline = $false; Error = '' }
        } finally {
            $resp.Dispose()
        }
    } catch [System.Net.WebException] {
        $we = $_.Exception
        $httpCode = 0
        if ($we.Response -is [System.Net.HttpWebResponse]) {
            $httpCode = [int]$we.Response.StatusCode
        }
        if ($httpCode -eq 403) {
            return @{ Ok = $false; StatusCode = 403; Body = ''; Offline = $false; Error = 'GitHub rate limit reached. Try again later or open the releases page.' }
        }
        if ($httpCode -eq 404) {
            return @{ Ok = $false; StatusCode = 404; Body = ''; Offline = $false; Error = 'No published release was found yet.' }
        }
        if ($httpCode -gt 0) {
            return @{ Ok = $false; StatusCode = $httpCode; Body = ''; Offline = $false; Error = "Update server returned HTTP $httpCode." }
        }
        return @{ Ok = $false; StatusCode = 0; Body = ''; Offline = $true; Error = 'Offline or unable to reach GitHub. Check your internet connection and try again.' }
    } catch {
        return @{ Ok = $false; StatusCode = 0; Body = ''; Offline = $true; Error = "Offline or unable to reach GitHub ($($_.Exception.Message))." }
    }
}

# Plain words for what the drive or the folder refused during an update ('' when it was something else).
function Get-UpdateDiskErrorText($Exception) {
    for ($e = $Exception; $null -ne $e; $e = $e.InnerException) {
        $code = [int64]$e.HResult -band 0xFFFF
        if ($e -is [IO.IOException] -and $code -in 39, 112) { return 'The drive is full. Free about 1 GB on the drive of this folder, then try again.' }
        if ($e -is [IO.PathTooLongException]) { return 'The path of this folder is too long for the update. Move the folder to a shorter place, for example C:\Games\Xiaohu, then try again.' }
        if ($e -is [UnauthorizedAccessException]) { return "Windows does not let the launcher write here ($($e.Message)). Move the folder to a place of your own, for example C:\Games\Xiaohu, or allow the launcher in your virus scanner, then try again." }
    }
    return ''
}

function Invoke-UpdateHttpDownloadFile {
    param(
        [Parameter(Mandatory)][string]$Url,
        [Parameter(Mandatory)][string]$OutPath,
        [string]$UserAgent = $UpdateUserAgent,
        [int]$TimeoutMs = 60000,
        [scriptblock]$OnProgress = $null,
        [scriptblock]$HttpDownload = $null
    )
    $headers = @{ 'User-Agent' = $UserAgent; 'Accept' = 'application/octet-stream' }
    $parent = Split-Path -Parent $OutPath
    if ($null -ne $HttpDownload) {
        if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
        try {
            $res = & $HttpDownload $Url $OutPath $headers $OnProgress
            if ($res -is [hashtable]) { return $res }
            $ok = Test-Path -LiteralPath $OutPath -PathType Leaf
            return @{ Ok = $ok; Bytes = $(if ($ok) { (Get-Item -LiteralPath $OutPath).Length } else { 0 }); Offline = (-not $ok); Error = $(if ($ok) { '' } else { 'Download did not produce a file.' }) }
        } catch {
            return @{ Ok = $false; Bytes = 0; Offline = $true; Error = "Download failed (offline or connection dropped): $($_.Exception.Message)" }
        }
    }
    try {
        if ($parent) { [void][IO.Directory]::CreateDirectory($parent) }
        try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch { }
        $req = [System.Net.HttpWebRequest]::Create($Url)
        $req.Method = 'GET'
        $req.UserAgent = $UserAgent
        $req.Accept = 'application/octet-stream'
        $req.Timeout = $TimeoutMs
        $req.ReadWriteTimeout = $TimeoutMs
        $req.AllowAutoRedirect = $true
        # A proxy that asks for the Windows sign-in gets it, as the browser gives it.
        try { if ($req.Proxy) { $req.Proxy.Credentials = [Net.CredentialCache]::DefaultNetworkCredentials } } catch { }
        $resp = $req.GetResponse()
        try {
            $total = [int64]$resp.ContentLength
            $inStream = $resp.GetResponseStream()
            $outStream = [IO.File]::Create($OutPath)
            try {
                $buf = New-Object byte[] 65536
                $done = [int64]0
                $lastTick = [Environment]::TickCount
                while ($true) {
                    $n = $inStream.Read($buf, 0, $buf.Length)
                    if ($n -le 0) { break }
                    $outStream.Write($buf, 0, $n)
                    $done += $n
                    if ($null -ne $OnProgress) {
                        $nowTick = [Environment]::TickCount
                        if (($nowTick - $lastTick) -ge 120 -or ($total -gt 0 -and $done -ge $total)) {
                            $lastTick = $nowTick
                            try { & $OnProgress $done $total } catch { }
                        }
                    }
                }
                # Windows PowerShell's .NET ends the stream quietly when the connection drops: only the length tells.
                if ($total -gt 0 -and $done -ne $total) { throw "the connection ended after $done of $total bytes" }
                if ($null -ne $OnProgress) { try { & $OnProgress $done $total } catch { } }
                return @{ Ok = $true; Bytes = $done; Offline = $false; Error = '' }
            } finally {
                $outStream.Dispose()
                $inStream.Dispose()
            }
        } finally {
            $resp.Dispose()
        }
    } catch {
        try { if (Test-Path -LiteralPath $OutPath) { Remove-Item -LiteralPath $OutPath -Force -ErrorAction SilentlyContinue } } catch { }
        $why = Get-UpdateDiskErrorText $_.Exception
        if ($why) { return @{ Ok = $false; Bytes = 0; Offline = $false; Error = $why } }
        return @{ Ok = $false; Bytes = 0; Offline = $true; Error = "Download failed (offline or connection interrupted): $($_.Exception.Message)" }
    }
}

function Invoke-CheckReleaseUpdate {
    param(
        [string]$LocalVersion,
        [string]$ApiUrl = $UpdateLatestApiUrl,
        [string]$UserAgent = $UpdateUserAgent,
        [scriptblock]$HttpGet = $null
    )
    $loc = ConvertTo-UpdateSemVer $LocalVersion
    if ($null -eq $loc) {
        return @{ Ok = $false; Offline = $false; HasUpdate = $false; UpToDate = $false; Error = "Local VERSION ('$LocalVersion') could not be read."; NotesUrl = $UpdateReleasesPageUrl }
    }
    $http = Invoke-UpdateHttpGetText -Url $ApiUrl -UserAgent $UserAgent -HttpGet $HttpGet
    if (-not $http.Ok) {
        return @{
            Ok           = $false
            Offline      = [bool]$http.Offline
            HasUpdate    = $false
            UpToDate     = $false
            LocalVersion = $loc.Text
            Error        = if ($http.Error) { [string]$http.Error } else { 'Could not check for updates.' }
            NotesUrl     = $UpdateReleasesPageUrl
        }
    }
    $rel = $null
    try {
        $rel = ConvertFrom-Json -InputObject ([string]$http.Body) -ErrorAction Stop
    } catch {
        return @{ Ok = $false; Offline = $false; HasUpdate = $false; UpToDate = $false; LocalVersion = $loc.Text; Error = 'Update check returned unreadable release data.'; NotesUrl = $UpdateReleasesPageUrl }
    }
    if ($rel.draft -or $rel.prerelease) {
        return @{ Ok = $true; Offline = $false; HasUpdate = $false; UpToDate = $true; LocalVersion = $loc.Text; RemoteVersion = $loc.Text; Error = ''; NotesUrl = $UpdateReleasesPageUrl }
    }
    $sel = Select-ReleaseUpdateAssets $rel
    if (-not $sel.Ok) {
        return @{ Ok = $false; Offline = $false; HasUpdate = $false; UpToDate = $false; LocalVersion = $loc.Text; Error = $sel.Error; NotesUrl = $UpdateReleasesPageUrl }
    }
    $cmp = Compare-UpdateVersion $loc.Text $sel.Tag
    if ($null -eq $cmp) {
        return @{ Ok = $false; Offline = $false; HasUpdate = $false; UpToDate = $false; LocalVersion = $loc.Text; Error = "Could not compare version $($loc.Text) with $($sel.Tag)."; NotesUrl = $sel.NotesUrl }
    }
    $newer = ($cmp -gt 0)
    return @{
        Ok           = $true
        Offline      = $false
        HasUpdate    = $newer
        UpToDate     = (-not $newer)
        LocalVersion = $loc.Text
        RemoteVersion= $sel.Version
        RemoteTag    = $sel.Tag
        BannerText   = $sel.BannerText
        NotesUrl     = $sel.NotesUrl
        HasAssets    = $sel.HasAssets
        ZipName      = $sel.ZipName
        ZipUrl       = $sel.ZipUrl
        ZipSize      = $sel.ZipSize
        SigName      = $sel.SigName
        SigUrl       = $sel.SigUrl
        MissingError = $sel.MissingError
        Error        = ''
    }
}

function Get-SshKeygenPath {
    $win = if ($env:SystemRoot) { $env:SystemRoot } else { 'C:\Windows' }
    $kg = Join-Path $win 'System32\OpenSSH\ssh-keygen.exe'
    if (Test-Path -LiteralPath $kg -PathType Leaf) { return $kg }
    $cmd = Get-Command 'ssh-keygen' -ErrorAction SilentlyContinue
    if ($cmd -and $cmd.Source) { return $cmd.Source }
    return ''
}

function Test-Ed25519FileSignature {
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [Parameter(Mandatory)][string]$SigPath,
        [Parameter(Mandatory)][string]$PubKeyPath,
        [Parameter(Mandatory)][string]$TempDir,
        [string]$KeygenPath = '',
        # Seconds for a 70 MB zip on an idle PC, minutes on one that is busy with something else.
        [int]$TimeoutMs = 600000
    )
    if (-not (Test-Path -LiteralPath $FilePath -PathType Leaf)) { return @{ Ok = $false; Output = ''; Error = "File to verify was not found: $FilePath" } }
    if (-not (Test-Path -LiteralPath $SigPath -PathType Leaf)) { return @{ Ok = $false; Output = ''; Error = "Signature file was not found: $SigPath" } }
    if (-not (Test-Path -LiteralPath $PubKeyPath -PathType Leaf)) { return @{ Ok = $false; Output = ''; Error = 'Release public key (RELEASE\release-key.pub) was not found.' } }
    $kg = if ($KeygenPath) { $KeygenPath } else { Get-SshKeygenPath }
    $byHand = 'Open Release notes and download the new version by hand.'
    if (-not $kg) { return @{ Ok = $false; NoTool = $true; Output = ''; Error = "This Windows has no OpenSSH client (ssh-keygen.exe), so the launcher cannot check the update's signature. $byHand" } }
    $pubRaw = ''
    try { $pubRaw = ([IO.File]::ReadAllText($PubKeyPath, [Text.Encoding]::ASCII)).Trim() } catch { }
    if ($pubRaw -notmatch '^ssh-ed25519\s+[A-Za-z0-9+/=]+') {
        return @{ Ok = $false; Output = ''; Error = 'RELEASE\release-key.pub does not contain a valid ssh-ed25519 key.' }
    }
    New-Item -ItemType Directory -Force -Path $TempDir | Out-Null
    $allowed = Join-Path $TempDir ('allowed-signers-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    try {
        [IO.File]::WriteAllText($allowed, "victory-release $pubRaw`n", [Text.Encoding]::ASCII)
        # The paths go in as variables: cmd puts them in once, between quotes, and reads nothing in them (a folder
        # may be called "R&D" or "100%"). /d: no AutoRun commands of this PC in between.
        $arg = '/d /v:off /c ""%XH_KEYGEN%" -Y verify -f "%XH_SIGNERS%" -I victory-release -n file -s "%XH_SIG%" < "%XH_FILE%""'
        $psi = New-Object Diagnostics.ProcessStartInfo($env:ComSpec, $arg)
        $psi.EnvironmentVariables['XH_KEYGEN'] = $kg
        $psi.EnvironmentVariables['XH_SIGNERS'] = $allowed
        $psi.EnvironmentVariables['XH_SIG'] = $SigPath
        $psi.EnvironmentVariables['XH_FILE'] = $FilePath
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $p = [Diagnostics.Process]::Start($psi)
        $outTask = $p.StandardOutput.ReadToEndAsync()
        $errTask = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit($TimeoutMs)) {
            # ssh-keygen too, not only the cmd around it: left alone it would keep the zip open.
            try { foreach ($c in @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id)" -ErrorAction Stop)) { if ($c.Name -like 'ssh-keygen*') { [Diagnostics.Process]::GetProcessById([int]$c.ProcessId).Kill() } } } catch { }
            try { $p.Kill() } catch { }
            [void]$p.WaitForExit(5000)
            return @{ Ok = $false; Slow = $true; Output = ''; Error = 'Checking the signature took too long, so nothing was changed. This PC is very busy, or a virus scanner holds the file. Try again in a moment.' }
        }
        $combined = ("$($outTask.Result)`n$($errTask.Result)").Trim()
        $good = ($p.ExitCode -eq 0) -and ($combined -match 'Good "file" signature for victory-release')
        if (-not $good -and $combined -match '(?i)(unknown|illegal) option|usage: ssh-keygen') {
            return @{ Ok = $false; NoTool = $true; Output = $combined; Error = "The OpenSSH client of this Windows is too old to check the update's signature. $byHand" }
        }
        if (-not $good) {
            return @{ Ok = $false; Output = $combined; Error = 'Release signature verification failed: the file was altered or not signed by the release key.' }
        }
        return @{ Ok = $true; Output = $combined; Error = '' }
    } catch {
        return @{ Ok = $false; Output = ''; Error = "Signature verification error: $($_.Exception.Message)" }
    } finally {
        try { if (Test-Path -LiteralPath $allowed) { Remove-Item -LiteralPath $allowed -Force -ErrorAction SilentlyContinue } } catch { }
    }
}

function Read-ReleaseManifestEntries([string]$ManifestPath) {
    if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
        return @{ Ok = $false; Entries = @(); Error = 'Signed RELEASE\MANIFEST.txt was not found in the update.' }
    }
    $list = New-Object System.Collections.Generic.List[hashtable]
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    try {
        foreach ($line in [IO.File]::ReadAllLines($ManifestPath, [Text.Encoding]::UTF8)) {
            if (-not $line -or $line.StartsWith('#')) { continue }
            $parts = $line -split '  ', 2
            if ($parts.Count -ne 2) {
                return @{ Ok = $false; Entries = @(); Error = "Malformed line in RELEASE\MANIFEST.txt: $line" }
            }
            $h = $parts[0].Trim().ToUpperInvariant()
            $rel = $parts[1].Trim().Replace('/', '\').TrimStart('\')
            if ($h -notmatch '^[0-9A-F]{64}$') {
                return @{ Ok = $false; Entries = @(); Error = "Invalid SHA-256 hash in RELEASE\MANIFEST.txt for $rel" }
            }
            if (-not $rel -or $rel -match '^[A-Za-z]:' -or $rel.StartsWith('\\') -or ($rel -split '\\' | Where-Object { $_ -eq '..' -or $_ -eq '.' }).Count -gt 0) {
                return @{ Ok = $false; Entries = @(); Error = "Unsafe path in RELEASE\MANIFEST.txt: $rel" }
            }
            if ($seen.Add($rel)) {
                $list.Add(@{ Hash = $h; Path = $rel })
            }
        }
    } catch {
        return @{ Ok = $false; Entries = @(); Error = "Could not read RELEASE\MANIFEST.txt: $($_.Exception.Message)" }
    }
    if ($list.Count -eq 0) {
        return @{ Ok = $false; Entries = @(); Error = 'RELEASE\MANIFEST.txt lists no files.' }
    }
    return @{ Ok = $true; Entries = @($list); Error = '' }
}

function Test-ExtractedManifestHashes([string]$ExtractedRoot, $Entries) {
    $bad = New-Object System.Collections.Generic.List[string]
    foreach ($e in @($Entries)) {
        $f = Join-Path $ExtractedRoot $e.Path
        if (-not (Test-Path -LiteralPath $f -PathType Leaf)) {
            $bad.Add("MISSING: $($e.Path)")
            continue
        }
        $got = (Get-FileHash -LiteralPath $f -Algorithm SHA256).Hash.ToUpperInvariant()
        if ($got -cne $e.Hash) {
            $bad.Add("CHANGED: $($e.Path)")
        }
    }
    return @{ Ok = ($bad.Count -eq 0); Bad = @($bad); Error = $(if ($bad.Count -gt 0) { "Extracted files failed manifest SHA-256 verification ($($bad.Count) mismatch(es): $($bad[0]))." } else { '' }) }
}

# Paths that belong to the player and must NEVER be overwritten or deleted during an in-place update.
function Test-IsProtectedUserDataPath([string]$RelPath) {
    if (-not $RelPath) { return $true }
    $norm = $RelPath.Replace('/', '\').TrimStart('\')
    if ($norm -match '^\.\\(.+)$') { $norm = $Matches[1] }
    $lower = $norm.ToLowerInvariant()
    $exactFiles = @(
        'victory-settings.txt',
        'launcher.ini',
        'controls.ini',
        'game_dir.txt',
        'victory.toml',
        'victory-report.txt'
    )
    if ($exactFiles -contains $lower) { return $true }
    if ($lower -like 'victory-settings.backup-*.txt') { return $true }
    if ($lower -like '*.log') { return $true }
    $firstSeg = ($lower -split '\\', 2)[0]
    $protectedDirs = @(
        'saves',
        'save-backups',
        'data',
        'mods',
        'cache',
        'shader-cache',
        'shaders-cache',
        'pipeline-cache',
        'pipelines',
        'nvidia-sdk',
        'fsr',
        'amd-fsr',
        'xess',
        'vfg',
        'logs',
        '.xiaohu-update'
    )
    if ($protectedDirs -contains $firstSeg) { return $true }
    return $false
}

# Files swapped last by the post-exit .cmd helper (so the running launcher and VERSION/RELEASE stay consistent).
function Test-IsDeferredUpdatePath([string]$RelPath) {
    if (-not $RelPath) { return $false }
    $lower = $RelPath.Replace('/', '\').TrimStart('\').ToLowerInvariant()
    if ($lower -in @('scripts\launcher-gui.ps1', 'scripts\launch-checks.ps1', 'xiaohu-launcher.cmd', 'version')) { return $true }
    if ($lower.StartsWith('release\')) { return $true }
    return $false
}

function Get-UpdateApplyPlan {
    param(
        [Parameter(Mandatory)][string]$InstallDir,
        [Parameter(Mandatory)][string]$ExtractedRoot,
        [Parameter(Mandatory)]$ManifestEntries
    )
    $immediate = New-Object System.Collections.Generic.List[string]
    $deferred = New-Object System.Collections.Generic.List[string]
    $skippedProtected = New-Object System.Collections.Generic.List[string]
    $replaceSet = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)

    foreach ($e in @($ManifestEntries)) {
        $rel = [string]$e.Path
        if (Test-IsProtectedUserDataPath $rel) {
            $skippedProtected.Add($rel)
            continue
        }
        [void]$replaceSet.Add($rel)
        if (Test-IsDeferredUpdatePath $rel) {
            $deferred.Add($rel)
        } else {
            $immediate.Add($rel)
        }
    }
    foreach ($rf in @('RELEASE\MANIFEST.txt', 'RELEASE\MANIFEST.txt.sig', 'RELEASE\release-key.pub', 'RELEASE\verify.ps1', 'RELEASE\VERIFY.md')) {
        if (Test-Path -LiteralPath (Join-Path $ExtractedRoot $rf) -PathType Leaf) {
            if ($replaceSet.Add($rf)) {
                $deferred.Add($rf)
            }
        }
    }

    $keptExisting = New-Object System.Collections.Generic.List[string]
    if (Test-Path -LiteralPath $InstallDir -PathType Container) {
        $rootNorm = $InstallDir.TrimEnd('\')
        foreach ($f in @(Get-ChildItem -LiteralPath $rootNorm -Recurse -File -Force -ErrorAction SilentlyContinue)) {
            $rel = $f.FullName.Substring($rootNorm.Length).TrimStart('\')
            if ($rel.ToLowerInvariant().StartsWith('.xiaohu-update\')) { continue }
            if (-not $replaceSet.Contains($rel)) {
                $keptExisting.Add($rel)
            }
        }
    }

    return @{
        Immediate        = @($immediate)
        Deferred         = @($deferred)
        SkippedProtected = @($skippedProtected)
        KeptExisting     = @($keptExisting)
    }
}

function Expand-UpdateZipSafely([string]$ZipPath, [string]$DestDir) {
    if (-not (Test-Path -LiteralPath $ZipPath -PathType Leaf)) {
        return @{ Ok = $false; ExtractedRoot = ''; Error = 'Update zip was not found.' }
    }
    try { Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction Stop } catch { }
    New-Item -ItemType Directory -Force -Path $DestDir | Out-Null
    $destFull = [IO.Path]::GetFullPath($DestDir).TrimEnd('\') + '\'
    $za = $null
    try {
        $za = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
        foreach ($entry in $za.Entries) {
            $raw = [string]$entry.FullName
            if (-not $raw) { continue }
            if ($raw -match '^[A-Za-z]:' -or $raw.StartsWith('/') -or $raw.StartsWith('\')) {
                return @{ Ok = $false; ExtractedRoot = ''; Error = "Refused unsafe archive path: $raw" }
            }
            $norm = $raw.Replace('/', '\')
            if (($norm -split '\\' | Where-Object { $_ -eq '..' }).Count -gt 0) {
                return @{ Ok = $false; ExtractedRoot = ''; Error = "Refused archive traversal path: $raw" }
            }
            $target = [IO.Path]::GetFullPath((Join-Path $DestDir $norm))
            if (-not $target.StartsWith($destFull, [StringComparison]::OrdinalIgnoreCase)) {
                return @{ Ok = $false; ExtractedRoot = ''; Error = "Refused archive path escaping destination: $raw" }
            }
        }
        # A release holds one folder with everything in it: its name is left out, it only makes the paths longer.
        $man = @($za.Entries | Where-Object { $_.FullName -match '^[^/\\]+[/\\]RELEASE[/\\]MANIFEST\.txt$' } | Select-Object -First 1)
        $top = if ($man.Count) { ($man[0].FullName -split '[/\\]')[0] + '\' } else { '' }
        if ($top -and @($za.Entries | Where-Object { -not $_.FullName.Replace('/', '\').StartsWith($top, [StringComparison]::Ordinal) }).Count) { $top = '' }
        foreach ($entry in $za.Entries) {
            $raw = [string]$entry.FullName
            if (-not $raw -or $raw.EndsWith('/') -or $raw.EndsWith('\')) { continue }
            $target = [IO.Path]::GetFullPath((Join-Path $DestDir ($raw.Replace('/', '\').Substring($top.Length))))
            if (-not $target.StartsWith($destFull, [StringComparison]::OrdinalIgnoreCase)) {
                return @{ Ok = $false; ExtractedRoot = ''; Error = "Refused archive path escaping destination: $raw" }
            }
            $pdir = Split-Path -Parent $target
            if ($pdir) { New-Item -ItemType Directory -Force -Path $pdir | Out-Null }
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $target, $true)
        }
    } catch {
        $why = Get-UpdateDiskErrorText $_.Exception
        return @{ Ok = $false; Disk = [bool]$why; ExtractedRoot = ''; Error = $(if ($why) { $why } else { "Could not extract update archive: $($_.Exception.Message)" }) }
    } finally {
        if ($null -ne $za) { $za.Dispose() }
    }

    # Locate release root: either DestDir directly or a single top-level release folder inside DestDir.
    if (Test-Path -LiteralPath (Join-Path $DestDir 'RELEASE\MANIFEST.txt') -PathType Leaf) {
        return @{ Ok = $true; ExtractedRoot = $DestDir; Error = '' }
    }
    $subDirs = @(Get-ChildItem -LiteralPath $DestDir -Directory -ErrorAction SilentlyContinue)
    foreach ($sd in $subDirs) {
        if (Test-Path -LiteralPath (Join-Path $sd.FullName 'RELEASE\MANIFEST.txt') -PathType Leaf) {
            return @{ Ok = $true; ExtractedRoot = $sd.FullName; Error = '' }
        }
    }
    return @{ Ok = $false; ExtractedRoot = ''; Error = 'Extracted archive does not contain RELEASE\MANIFEST.txt.' }
}

function Get-UpdateStagingDir([string]$InstallDir, [string]$GameDir = '') {
    # Always stage on the same drive as the install/game folder (never C:\Users\...\Temp when installed elsewhere).
    $base = Join-Path $InstallDir '.xiaohu-update'
    return Join-Path $base ('s-' + [guid]::NewGuid().ToString('N').Substring(0, 6))
}

# Held while an update is made: a second launcher window must neither start one nor clear away its files.
function Open-UpdateLock([string]$InstallDir) {
    $base = Join-Path $InstallDir '.xiaohu-update'
    [void][IO.Directory]::CreateDirectory($base)
    try { return [IO.File]::Open((Join-Path $base 'busy.lock'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None) }
    catch [IO.IOException] { return $null }
}

# unfinished.txt: written before the first file is put in place, removed when the last one is. Found at a start, the
# update was broken off (power cut, closed window): the launcher then asks for the update again without waiting a day.
function Test-UpdateUnfinished([string]$InstallDir) {
    return (Test-Path -LiteralPath (Join-Path $InstallDir '.xiaohu-update\unfinished.txt') -PathType Leaf)
}
function Clear-UpdateUnfinished([string]$InstallDir) {
    try { [IO.File]::Delete((Join-Path $InstallDir '.xiaohu-update\unfinished.txt')) } catch { }
}

# An update that was broken off (power cut, window ended) left new files beside old ones: puts the old version back whole.
# <staging>\u holds every old file that was or would be replaced, <staging>\added.txt names the files the old version did
# not have. Call it with the lock held. $false: files are in use, everything stays for the next try.
function Restore-UnfinishedUpdate([string]$InstallDir) {
    $base = Join-Path $InstallDir '.xiaohu-update'
    if (-not (Test-UpdateUnfinished $InstallDir)) { return $true }
    $now = ''
    try { $now = [IO.File]::ReadAllText((Join-Path $InstallDir 'VERSION')).Trim() } catch { }
    # VERSION is the last file to be put in place: with the new number in it nothing is missing.
    if ($now -and $now -ceq [IO.File]::ReadAllText((Join-Path $base 'unfinished.txt')).Trim()) { Clear-UpdateUnfinished $InstallDir; return $true }
    foreach ($dir in [IO.Directory]::GetDirectories($base)) {
        $undo = Join-Path $dir 'u'
        $list = Join-Path $dir 'added.txt'
        if (-not [IO.File]::Exists($list)) { continue }
        # Another VERSION than the one kept: the player has unpacked a release by hand since. That one stays.
        $was = ''
        try { $was = [IO.File]::ReadAllText((Join-Path $undo 'VERSION')).Trim() } catch { }
        if ($now -and $was -cne $now) { [IO.File]::Delete($list); continue }
        $old = @([IO.Directory]::GetFiles($undo, '*', [IO.SearchOption]::AllDirectories) | ForEach-Object { $_.Substring($undo.Length + 1) })
        $added = @([IO.File]::ReadAllLines($list) | Where-Object { $_ })
        foreach ($rel in $old + $added) {
            $dst = Join-Path $InstallDir $rel
            if (-not [IO.File]::Exists($dst)) { continue }
            try { [IO.File]::SetAttributes($dst, [IO.FileAttributes]::Normal); [IO.File]::Open($dst, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None).Dispose() } catch { return $false }
        }
        # Broken off in here it starts again: a file leaves $undo only by its way home, VERSION as the last one.
        try {
            foreach ($rel in $added) { [IO.File]::Delete((Join-Path $InstallDir $rel)) }
            foreach ($rel in @($old | Where-Object { $_ -ine 'VERSION' }) + @($old | Where-Object { $_ -ieq 'VERSION' })) {
                $dst = Join-Path $InstallDir $rel
                [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($dst))
                [IO.File]::Delete($dst)
                [IO.File]::Move((Join-Path $undo $rel), $dst)
            }
            [IO.File]::Delete($list)
        } catch { return $false }
    }
    return $true
}

# At a start, and (-Now) when the window itself gives an update up. ready.txt: the update waits for its helper, which
# takes the lock as soon as the window is gone; in between a second window must not take the files from under it.
function Remove-StaleUpdateStaging([string]$InstallDir, [switch]$Now) {
    try {
        $base = Join-Path $InstallDir '.xiaohu-update'
        if (Test-Path -LiteralPath $base -PathType Container) {
            $lock = Open-UpdateLock $InstallDir
            if ($null -eq $lock) { return }
            try {
                if (-not $Now -and (Test-UpdateUnfinished $InstallDir)) {
                    foreach ($d in [IO.Directory]::GetDirectories($base)) {
                        $age = ([DateTime]::UtcNow - [IO.File]::GetLastWriteTimeUtc((Join-Path $d 'ready.txt'))).TotalSeconds
                        if ($age -ge 0 -and $age -lt 20) { return }
                    }
                }
                if (-not (Restore-UnfinishedUpdate $InstallDir)) { return }
                foreach ($d in [IO.Directory]::GetDirectories($base)) { Remove-Item -LiteralPath $d -Recurse -Force -ErrorAction SilentlyContinue }
            } finally { $lock.Dispose() }
            if (-not (Test-UpdateUnfinished $InstallDir)) { Remove-Item -LiteralPath $base -Recurse -Force -ErrorAction SilentlyContinue }
        }
    } catch { }
}

# Puts the checked files in place, all of them or none. Each old file is kept in $UndoDir until the end and comes back
# when a later one cannot be placed. Every step swaps a whole file, so a power cut never leaves half of one.
# $Remove: files to take away (they go to $UndoDir too).
function Install-UpdateFiles([string]$InstallDir, [string]$ExtractedRoot, [string[]]$RelPaths, [string]$UndoDir, [string[]]$Remove = @()) {
    # First look whether every file can be replaced (a virus scanner lets go after a moment; a running game does not).
    $tries = 0
    foreach ($rel in @($RelPaths) + @($Remove)) {
        $dst = Join-Path $InstallDir $rel
        if (-not [IO.File]::Exists($dst)) { continue }
        while ($true) {
            try {
                $attr = [IO.File]::GetAttributes($dst)
                if ($attr -band [IO.FileAttributes]::ReadOnly) { [IO.File]::SetAttributes($dst, ($attr -band (-bnot [IO.FileAttributes]::ReadOnly))) }
                [IO.File]::Open($dst, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None).Dispose()
                break
            } catch {
                $why = Get-UpdateDiskErrorText $_.Exception.InnerException
                if ($why) { return @{ Ok = $false; Error = "Nothing was changed. $why" } }
                if ($tries -ge 10) { return @{ Ok = $false; Error = "Nothing was changed: $rel is in use by another program. Close the game, wait a moment, then try again." } }
                $tries++
                Start-Sleep -Milliseconds 500
            }
        }
    }
    $done = New-Object System.Collections.Generic.List[object]
    try {
        foreach ($rel in @($Remove)) {
            $dst = Join-Path $InstallDir $rel
            if (-not [IO.File]::Exists($dst)) { continue }
            $old = Join-Path $UndoDir $rel
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($old))
            [IO.File]::Move($dst, $old)
            $done.Add(@($dst, $old))
        }
        foreach ($rel in @($RelPaths)) {
            $src = Join-Path $ExtractedRoot $rel
            $dst = Join-Path $InstallDir $rel
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($dst))
            if (-not [IO.File]::Exists($dst)) {
                [IO.File]::Move($src, $dst)
                $done.Add(@($dst, ''))
                continue
            }
            $old = Join-Path $UndoDir $rel
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($old))
            for ($n = 0; ; $n++) {
                try { [IO.File]::Replace($src, $dst, $old); break } catch { }
                # Replace can stop between its two renames: the old file then waits in $old.
                if (-not [IO.File]::Exists($dst) -and [IO.File]::Exists($old)) { [IO.File]::Move($old, $dst) }
                # Some drives (network, memory card) know no Replace: two renames then.
                try {
                    if ([IO.File]::Exists($old)) { [IO.File]::Delete($old) }
                    [IO.File]::Move($dst, $old)
                    try { [IO.File]::Move($src, $dst) } catch { [IO.File]::Move($old, $dst); throw }
                    break
                } catch { if ($n -ge 5) { throw }; Start-Sleep -Milliseconds 400 }
            }
            $done.Add(@($dst, $old))
        }
        return @{ Ok = $true; Error = '' }
    } catch {
        $why = Get-UpdateDiskErrorText $_.Exception
        if (-not $why) { $why = $_.Exception.Message }
        $left = 0
        for ($i = $done.Count - 1; $i -ge 0; $i--) {
            try {
                if ($done[$i][1]) { if ([IO.File]::Exists($done[$i][0])) { [IO.File]::Delete($done[$i][0]) }; [IO.File]::Move($done[$i][1], $done[$i][0]) }
                else { [IO.File]::Delete($done[$i][0]) }
            } catch { $left++ }
        }
        if ($left) { return @{ Ok = $false; Broken = $true; Error = "The update stopped half way ($why) and $left files could not be put back. Close the game and update again." } }
        return @{ Ok = $false; Error = "The update could not be put in place and the old version is back. $why" }
    }
}

# Replacement shaders the version here brought along, that the new version has no more. The game loads every file in
# that folder, so one taken out of the release must go here too. Only files that are unchanged since that version.
function Get-DroppedShaderFiles([string]$InstallDir, $NewEntries) {
    $old = Read-ReleaseManifestEntries (Join-Path $InstallDir 'RELEASE\MANIFEST.txt')
    if (-not $old.Ok) { return @() }
    $new = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    foreach ($e in @($NewEntries)) { [void]$new.Add([string]$e.Path) }
    return @(foreach ($e in $old.Entries) {
            if ($e.Path -notlike 'target\shader-replace\*' -or $new.Contains($e.Path)) { continue }
            $f = Join-Path $InstallDir $e.Path
            if ((Test-Path -LiteralPath $f -PathType Leaf) -and (Get-FileHash -LiteralPath $f -Algorithm SHA256).Hash -eq $e.Hash) { $e.Path }
        })
}

# It lies in <install>\.xiaohu-update\<staging>\ and finds every folder from its own place (%~dp0): the file is plain
# ASCII and a folder name with letters outside ASCII written into it came out as "?" (nothing was copied and the
# launcher did not come back). No delayed expansion: a "!" in a folder name stays. VERSION goes last and only when all
# the others are there: an update that broke off here is offered again. It deletes no folder.
function New-UpdateSwapHelperCmd {
    param(
        [Parameter(Mandatory)][string]$HelperPath,
        [Parameter(Mandatory)][int]$WaitPid,
        [Parameter(Mandatory)][string]$InstallDir,
        [Parameter(Mandatory)][string]$ExtractedRoot,
        [Parameter(Mandatory)][string[]]$DeferredRelPaths,
        [Parameter(Mandatory)][string]$StagingDir,
        [switch]$NoRestart
    )
    $here = [IO.Path]::GetFullPath([IO.Path]::GetDirectoryName($HelperPath)).TrimEnd('\')
    $install = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
    $from = [IO.Path]::GetFullPath($ExtractedRoot).TrimEnd('\')
    if ([IO.Path]::GetDirectoryName([IO.Path]::GetDirectoryName($here)).TrimEnd('\') -ine $install) { throw "the update helper must lie two folders below $install" }
    if (-not $from.StartsWith($here + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'the unpacked update must lie beside its helper' }
    $sub = $from.Substring($here.Length + 1)
    $names = @($DeferredRelPaths | ForEach-Object { $_.Replace('/', '\').TrimStart('\') })
    foreach ($n in @($names) + $sub) { if ($n -match '[^\x20-\x7e]|["&|<>%^!*?]') { throw "the update helper cannot name this file: $n" } }

    $lines = New-Object System.Collections.Generic.List[string]
    $lines.Add('@echo off')
    $lines.Add('setlocal disabledelayedexpansion')
    $lines.Add('for %%I in ("%~dp0..\..") do set "INSTALL=%%~fI"')
    $lines.Add("set `"SRC=%~dp0$sub`"")
    $lines.Add('set "BAD="')
    $lines.Add('set /a WAIT=0')
    $lines.Add(':waitloop')
    $lines.Add("tasklist /FI `"PID eq $WaitPid`" /NH 2>nul | findstr /R /C:`" $WaitPid `">nul")
    $lines.Add('if errorlevel 1 goto swap')
    $lines.Add('set /a WAIT+=1')
    $lines.Add('if %WAIT% GEQ 60 goto swap')
    $lines.Add('ping -n 2 127.0.0.1 >nul')
    $lines.Add('goto waitloop')
    $lines.Add(':swap')
    # The files are put in place with the lock held (handle 9), so that a launcher started meanwhile leaves them alone.
    $lines.Add('set "RAN="')
    $lines.Add('set /a WAIT=0')
    $lines.Add(':locked')
    $lines.Add('call :work 9>>"%~dp0..\busy.lock"')
    $lines.Add('if defined RAN goto after')
    $lines.Add('set /a WAIT+=1')
    $lines.Add('if %WAIT% GEQ 30 goto after')
    $lines.Add('ping -n 2 127.0.0.1 >nul')
    $lines.Add('goto locked')
    $lines.Add(':after')
    if (-not $NoRestart) {
        # Not started with "call" or a second cmd: both read the folder's name once more (%, &, brackets).
        $lines.Add('if exist "%INSTALL%\scripts\launcher-gui.ps1" endlocal & "%INSTALL%\Xiaohu-Launcher.cmd"')
    }
    $lines.Add('exit /b 0')
    $lines.Add(':work')
    $lines.Add('set "RAN=1"')
    foreach ($n in @($names | Where-Object { $_ -ine 'VERSION' })) { $lines.Add("call :put `"$n`" `"$([IO.Path]::GetDirectoryName($n))`"") }
    if ($names -contains 'VERSION') { $lines.Add('if not defined BAD call :put "VERSION" ""') }
    $lines.Add('if not defined BAD del "%~dp0..\unfinished.txt" >nul 2>nul')
    # Not finished: the ready mark goes, so that the launcher started now puts the old version back at once.
    $lines.Add('if defined BAD del "%~dp0ready.txt" >nul 2>nul')
    $lines.Add('exit /b 0')
    $lines.Add(':put')
    $lines.Add('if not "%~2"=="" if not exist "%INSTALL%\%~2\" mkdir "%INSTALL%\%~2"')
    $lines.Add('set /a TRY=0')
    $lines.Add(':again')
    $lines.Add('attrib -R "%INSTALL%\%~1" >nul 2>nul')
    # Moved, not copied: the unpacked file is on the disk already (flushed), a power cut cannot leave an empty one.
    $lines.Add('move /Y "%SRC%\%~1" "%INSTALL%\%~1" >nul 2>nul && exit /b 0')
    $lines.Add('set /a TRY+=1')
    $lines.Add('if %TRY% GEQ 8 goto giveup')
    $lines.Add('ping -n 2 127.0.0.1 >nul')
    $lines.Add('goto again')
    $lines.Add(':giveup')
    $lines.Add('set "BAD=1"')
    $lines.Add('exit /b 1')
    [void][IO.Directory]::CreateDirectory($here)
    [IO.File]::WriteAllText($HelperPath, (($lines -join "`r`n") + "`r`n"), [Text.Encoding]::ASCII)
    return $HelperPath
}

function Invoke-PrepareAndApplyUpdate {
    param(
        [Parameter(Mandatory)][string]$InstallDir,
        [Parameter(Mandatory)][hashtable]$UpdateInfo,
        [int]$LauncherPid = $PID,
        [bool]$GameRunning = $false,
        [string]$GameDir = '',
        [string]$StagingDir = '',
        [string]$KeygenPath = '',
        [scriptblock]$OnProgress = $null,
        [scriptblock]$HttpDownload = $null,
        [switch]$NoRestart
    )
    $report = {
        param([string]$Stage, [int]$Pct, [string]$Text)
        if ($null -ne $OnProgress) { try { & $OnProgress $Stage $Pct $Text } catch { } }
    }
    if ($GameRunning) {
        return @{ Ok = $false; Refused = $true; Stage = 'guard'; Error = 'Cannot update while the game is running. Close the game first.' }
    }
    if (-not $UpdateInfo -or -not $UpdateInfo.HasAssets -or -not $UpdateInfo.ZipUrl -or -not $UpdateInfo.SigUrl) {
        $msg = if ($UpdateInfo -and $UpdateInfo.MissingError) { [string]$UpdateInfo.MissingError } else { 'Release package or signature link is missing.' }
        return @{ Ok = $false; Refused = $true; Stage = 'guard'; Error = $msg }
    }
    $pubKey = Join-Path $InstallDir 'RELEASE\release-key.pub'
    if (-not (Test-Path -LiteralPath $pubKey -PathType Leaf)) {
        return @{ Ok = $false; Refused = $true; Stage = 'guard'; Error = 'Cannot verify release signature: local RELEASE\release-key.pub was not found.' }
    }
    $stage = if ($StagingDir) { $StagingDir } else { Get-UpdateStagingDir $InstallDir $GameDir }
    $lock = $null
    try { $lock = Open-UpdateLock $InstallDir }
    catch {
        $why = Get-UpdateDiskErrorText $_.Exception
        return @{ Ok = $false; Stage = 'guard'; Error = $(if ($why) { $why } else { "Update failed: $($_.Exception.Message)" }) }
    }
    if ($null -eq $lock) { return @{ Ok = $false; Stage = 'guard'; Error = 'Another launcher window is updating this folder already. Let it finish.' } }
    $cleanup = {
        try { if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue } } catch { }
    }
    $keepLock = $false
    try {
        # An earlier try that was broken off goes back first: what lies here now must be one whole version.
        if (-not (Restore-UnfinishedUpdate $InstallDir)) {
            return @{ Ok = $false; Stage = 'guard'; Error = 'The last update did not finish and some of its files are in use. Close the game and other launcher windows, then try again.' }
        }
        [void][IO.Directory]::CreateDirectory($stage)
        # The zip and the unpacked files lie side by side (about four times the zip); the old files are only moved.
        $freeMB = [int64]-1
        try { $freeMB = [int64]([IO.DriveInfo]::new([IO.Path]::GetPathRoot([IO.Path]::GetFullPath($stage))).AvailableFreeSpace / 1MB) } catch { }
        $needMB = [int64]([int64]$UpdateInfo.ZipSize * 5 / 1MB)
        if ($freeMB -ge 0 -and $freeMB -lt $needMB) {
            & $cleanup
            return @{ Ok = $false; Stage = 'space'; Error = "The update needs about $needMB MB on the drive of this folder, and $freeMB MB are free. Free some space, then try again." }
        }
        $zipName = if ($UpdateInfo.ZipName) { [IO.Path]::GetFileName([string]$UpdateInfo.ZipName) } else { 'release.zip' }
        $sigName = if ($UpdateInfo.SigName) { [IO.Path]::GetFileName([string]$UpdateInfo.SigName) } else { "$zipName.sig" }
        $zipLocal = Join-Path $stage $zipName
        $sigLocal = Join-Path $stage $sigName

        & $report 'download' 5 "Downloading $zipName..."
        $dlZip = Invoke-UpdateHttpDownloadFile -Url $UpdateInfo.ZipUrl -OutPath $zipLocal -HttpDownload $HttpDownload -OnProgress {
            param($done, $total)
            $tot = if ($total -gt 0) { $total } elseif ($UpdateInfo.ZipSize -gt 0) { [int64]$UpdateInfo.ZipSize } else { 0 }
            if ($tot -gt 0) {
                $pct = [int][Math]::Min(65, 5 + [Math]::Floor(($done * 60.0) / $tot))
                $mbDone = ($done / 1MB).ToString('0.0', [Globalization.CultureInfo]::InvariantCulture)
                $mbTot = ($tot / 1MB).ToString('0.0', [Globalization.CultureInfo]::InvariantCulture)
                & $report 'download' $pct "Downloading $zipName ($mbDone / $mbTot MB)..."
            } else {
                $mbDone = ($done / 1MB).ToString('0.0', [Globalization.CultureInfo]::InvariantCulture)
                & $report 'download' 35 "Downloading $zipName ($mbDone MB)..."
            }
        }
        if (-not $dlZip.Ok) {
            & $cleanup
            return @{ Ok = $false; Offline = [bool]$dlZip.Offline; Stage = 'download'; Error = $dlZip.Error }
        }

        & $report 'download' 68 "Downloading signature ($sigName)..."
        $dlSig = Invoke-UpdateHttpDownloadFile -Url $UpdateInfo.SigUrl -OutPath $sigLocal -HttpDownload $HttpDownload
        if (-not $dlSig.Ok) {
            & $cleanup
            return @{ Ok = $false; Offline = [bool]$dlSig.Offline; Stage = 'download'; Error = $dlSig.Error }
        }

        & $report 'verify' 74 'Verifying Ed25519 release signature...'
        $vZip = Test-Ed25519FileSignature -FilePath $zipLocal -SigPath $sigLocal -PubKeyPath $pubKey -TempDir $stage -KeygenPath $KeygenPath
        if (-not $vZip.Ok) {
            & $cleanup
            return @{ Ok = $false; Refused = (-not $vZip.Slow); NoTool = [bool]$vZip.NoTool; Stage = 'verify-zip'; Error = $vZip.Error }
        }

        & $report 'extract' 82 'Extracting verified release archive...'
        $extDir = Join-Path $stage 'x'
        $ext = Expand-UpdateZipSafely -ZipPath $zipLocal -DestDir $extDir
        if (-not $ext.Ok) {
            & $cleanup
            return @{ Ok = $false; Refused = (-not $ext.Disk); Stage = 'extract'; Error = $ext.Error }
        }
        $extRoot = $ext.ExtractedRoot

        & $report 'verify' 88 'Verifying signed file manifest and SHA-256 checksums...'
        $manPath = Join-Path $extRoot 'RELEASE\MANIFEST.txt'
        $manSigPath = Join-Path $extRoot 'RELEASE\MANIFEST.txt.sig'
        $vMan = Test-Ed25519FileSignature -FilePath $manPath -SigPath $manSigPath -PubKeyPath $pubKey -TempDir $stage -KeygenPath $KeygenPath
        if (-not $vMan.Ok) {
            & $cleanup
            return @{ Ok = $false; Refused = $true; Stage = 'verify-manifest'; Error = "Manifest signature invalid: $($vMan.Error)" }
        }
        $man = Read-ReleaseManifestEntries $manPath
        if (-not $man.Ok) {
            & $cleanup
            return @{ Ok = $false; Refused = $true; Stage = 'manifest'; Error = $man.Error }
        }
        $hashCheck = Test-ExtractedManifestHashes -ExtractedRoot $extRoot -Entries $man.Entries
        if (-not $hashCheck.Ok) {
            & $cleanup
            return @{ Ok = $false; Refused = $true; Stage = 'verify-hashes'; Error = $hashCheck.Error }
        }

        # The signature says who made the zip, not which version it is. An old release, rightly signed, offered under a
        # new number would put known faults back: the version inside must be the one that was offered.
        $zipVer = $null
        if (@($man.Entries | Where-Object { $_.Path -ieq 'VERSION' }).Count) {
            $zipVer = ConvertTo-UpdateSemVer ("$(@([IO.File]::ReadAllLines((Join-Path $extRoot 'VERSION')) | Where-Object { $_.Trim() })[0])")
        }
        $wantVer = ConvertTo-UpdateSemVer ([string]$UpdateInfo.RemoteVersion)
        if ($null -eq $zipVer -or $null -eq $wantVer -or $zipVer.Major -ne $wantVer.Major -or $zipVer.Minor -ne $wantVer.Minor -or $zipVer.Patch -ne $wantVer.Patch) {
            & $cleanup
            $has = if ($zipVer) { "version $($zipVer.Text)" } else { 'no version number' }
            return @{ Ok = $false; Refused = $true; Stage = 'verify-version'; Error = "The package offered as version $($UpdateInfo.RemoteVersion) has $has inside. Nothing was changed." }
        }

        & $report 'apply' 93 'Installing updated files (keeping settings, saves, mods, and caches)...'
        $plan = Get-UpdateApplyPlan -InstallDir $InstallDir -ExtractedRoot $extRoot -ManifestEntries $man.Entries
        $helperPath = Join-Path $stage 'apply-update.cmd'
        $null = New-UpdateSwapHelperCmd -HelperPath $helperPath -WaitPid $LauncherPid -InstallDir $InstallDir -ExtractedRoot $extRoot -DeferredRelPaths $plan.Deferred -StagingDir $stage -NoRestart:$NoRestart
        $dropped = @(Get-DroppedShaderFiles $InstallDir $man.Entries)
        # What Restore-UnfinishedUpdate needs, all of it before the first file is changed.
        $undoDir = Join-Path $stage 'u'
        foreach ($rel in $plan.Deferred) {
            $f = Join-Path $InstallDir $rel
            if (-not [IO.File]::Exists($f)) { continue }
            [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName((Join-Path $undoDir $rel)))
            [IO.File]::Copy($f, (Join-Path $undoDir $rel), $true)
        }
        [IO.File]::WriteAllLines((Join-Path $stage 'added.txt'), [string[]]@(@($plan.Immediate) + @($plan.Deferred) | Where-Object { -not [IO.File]::Exists((Join-Path $InstallDir $_)) }))
        # On the disk, not only in memory, before anything is renamed: a power cut must not leave empty files.
        foreach ($f in @([IO.Directory]::GetFiles($extRoot, '*', [IO.SearchOption]::AllDirectories)) + @([IO.Directory]::GetFiles($undoDir, '*', [IO.SearchOption]::AllDirectories)) + (Join-Path $stage 'added.txt')) {
            [IO.File]::SetAttributes($f, [IO.FileAttributes]::Normal)
            $fs = [IO.File]::Open($f, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite)
            try { $fs.Flush($true) } finally { $fs.Dispose() }
        }
        [IO.File]::WriteAllText((Join-Path $InstallDir '.xiaohu-update\unfinished.txt'), "$($zipVer.Text)`r`n")
        $put = Install-UpdateFiles -InstallDir $InstallDir -ExtractedRoot $extRoot -RelPaths $plan.Immediate -UndoDir $undoDir -Remove $dropped
        if (-not $put.Ok) {
            if (-not $put.Broken) { Clear-UpdateUnfinished $InstallDir; & $cleanup }
            return @{ Ok = $false; Refused = $false; Stage = 'apply'; Error = $put.Error }
        }
        [IO.File]::WriteAllText((Join-Path $stage 'ready.txt'), '')
        & $report 'ready' 100 "Ready to finish updating to Xiaohu v$($UpdateInfo.RemoteVersion)..."
        # Held until this window is gone (Windows closes it then): the helper takes it over.
        $keepLock = $true
        return @{
            Ok            = $true
            Lock          = $lock
            Refused       = $false
            Stage         = 'ready'
            NewVersion    = [string]$UpdateInfo.RemoteVersion
            HelperCmd     = $helperPath
            StagingDir    = $stage
            ExtractedRoot = $extRoot
            Plan          = $plan
            Error         = ''
        }
    } catch {
        $why = Get-UpdateDiskErrorText $_.Exception
        # The old files lie in the staging folder: it goes only when they are home.
        $isBack = $false
        try { $isBack = Restore-UnfinishedUpdate $InstallDir } catch { }
        if ($isBack) { & $cleanup }
        return @{ Ok = $false; Refused = $false; Stage = 'error'; Error = $(if ($why) { $why } else { "Update failed: $($_.Exception.Message)" }) }
    } finally {
        if ($null -ne $lock -and -not $keepLock) { $lock.Dispose() }
    }
}

# The table of the self test: under which names each way to prepare shaders makes them, and under which the game asks for
# them. The real start scripts run whole, in a copy of the scripts folder under $Root with a LOCALAPPDATA of its own, where
# a small script stands in for victory.exe and the card and the memory of the PC are made up. What victory.exe makes of the
# environment it gets and of the two settings files is worked out by $nameOf, by its own rules (resolve_settings_updates,
# hwrt_policy, pipelines_override). Returns what is wrong, one line each; $Table gets the rows.
function Test-ShaderNameTable([string]$Root, $Table = (New-Object System.Collections.ArrayList)) {
    $wrong = @()
    $box = Join-Path $Root 'shader names'
    $utf8 = New-Object Text.UTF8Encoding($false)
    $game = Join-Path $box 'game'; $local = Join-Path $box 'local'; $iniDir = Join-Path $local 'victory\data\7952987A'
    $moved = Join-Path $box 'moved pipelines'; $cache = Join-Path $box 'moved cache'; $usual = Join-Path $local 'victory\cache\pipelines'
    $dlss = Join-Path $box 'nvidia-sdk\Streamline\bin\x64'; $fsr = Join-Path $box 'amd-sdk\FidelityFX\bin'
    New-Item -ItemType Directory -Force (Join-Path $box 'scripts'), (Join-Path $local 'Temp'), (Join-Path $box 'D3D12'), $game, $dlss, $fsr | Out-Null
    foreach ($f in 'launch-checks.ps1', 'play-foxhound.ps1', 'play-gta6-framegen.ps1', 'prepare-shaders.ps1') { Copy-Item -LiteralPath (Join-Path $scripts $f) -Destination (Join-Path $box 'scripts') }
    foreach ($f in (Join-Path $game 'game_scarlett_master.exe'), (Join-Path $game 'shaders.rpf'), (Join-Path $box 'D3D12\D3D12Core.dll'), (Join-Path $dlss 'nvngx_dlss.dll'), (Join-Path $dlss 'sl.interposer.dll'),
        (Join-Path $fsr 'amd_fidelityfx_loader_dx12.dll'), (Join-Path $fsr 'amd_fidelityfx_upscaler_dx12.dll'), (Join-Path $fsr 'amd_fidelityfx_framegeneration_dx12.dll')) { [IO.File]::WriteAllText($f, 'x', $utf8) }
    [IO.File]::WriteAllBytes((Join-Path $game 'game_scarlett_master.exe'), (New-Object byte[] (1MB + 64)))
    [IO.File]::WriteAllText((Join-Path $box 'scripts\cpu-check.ps1'), "exit 0`r`n", $utf8)
    [IO.File]::WriteAllText((Join-Path $box 'victory.ps1'), 'if ($args[0] -in ''preload'', ''run'') { $global:XiaohuNames.Seen = @{ __ARGS = "$args" }; Get-ChildItem Env: | ForEach-Object { $global:XiaohuNames.Seen[$_.Name] = $_.Value } }; exit 0', $utf8)
    [IO.File]::AppendAllText((Join-Path $box 'scripts\launch-checks.ps1'), @'

function Resolve-XiaohuExe { Join-Path $global:XiaohuNames.Box 'victory.ps1' }
function Get-SelectedCard([string]$Named) { [pscustomobject]@{ Name = $(if ($Named) { $Named } else { $global:XiaohuNames.Card }); DedicatedMB = [int64]12282; DriverVersion = ''; IsIntegrated = $false } }
function Get-CardOwnMB([string]$Named, [switch]$NameOnly) { if ($NameOnly) { (Get-SelectedCard $Named).Name } else { [int64]12282 } }
function Get-LaunchReadings { @{ RamMB = [int64]$global:XiaohuNames.Ram; CommitMB = [int64]90000; PageDrives = @(); DataDrive = ''; GameDrive = ''; FreeMB = @{}; Hags = 'on' } }
function Get-CimInstance { [pscustomobject]@{ TotalPhysicalMemory = [int64]$global:XiaohuNames.Ram * 1MB; NumberOfCores = 8 } }
function Get-ScreenHz { $global:XiaohuNames.Hz }
function Get-Process { }
function Read-Host { '' }
function Get-NvidiaDriverAdvice { }
function Get-MissingRuntimeLine { '' }
function Initialize-FsrFiles { }
function Get-DriverShaderCacheDriveInfo { @{ DriverDrive = 'C:'; DriverFreeMB = 90000; CacheDrive = 'C:'; CacheFreeMB = 90000; SameDrive = $true; Summary = ''; Warning = ''; TooLow = '' } }
function Get-ShaderKey([string]$VictoryExe, [string]$SettingsFile, [string]$Repo, [string]$CacheDir, [switch]$ProbeCache, [switch]$Ram16, [string]$GpuName, [switch]$EnvReady) {
    $now = @{}; Get-ChildItem Env: | ForEach-Object { $now[$_.Name] = $_.Value }
    if ($CacheDir) { $now['XIAOHU_CACHE_DIR'] = $CacheDir }
    @{ Ok = $true; Hash = ('a' * 64); Short = 'aaaaaaaa'; PipelinesDir = (& $global:XiaohuNames.NameOf $now).Dir; Error = ''; LegacyHits = 0; V3Blobs = 0; V3Listed = 0; WarmCount = 0; ListedTotal = 0; DriverChanged = $false }
}
'@, $utf8)
    $file = Join-Path $box $SettingsName; $ini = Join-Path $iniDir 'settings.ini'
    $nameOf = {
        param([hashtable]$Env)
        $said = Read-VictorySettingsMap $file
        $get = {
            param([string[]]$Names)
            foreach ($n in $Names) {
                $v = "$($Env[$n])".Trim()
                # A XIAOHU_ line of the file is dropped where the environment has the VICTORY_ name.
                if (-not $v -and -not ($n -like 'XIAOHU_*' -and "$($Env[$n -replace '^XIAOHU_', 'VICTORY_'])".Trim())) { $v = "$($said[$n])".Trim() }
                if ($v) { return $v }
            }
            ''
        }
        $rows = @{}
        if (Test-Path -LiteralPath $ini) { foreach ($l in [IO.File]::ReadAllLines($ini)) { if ($l -match '^\s*(\w+)\s*=\s*(.*?)\s*$') { $rows[$Matches[1]] = $Matches[2] } } }
        $rt = & $get @('XIAOHU_HW_RT', 'VICTORY_HW_RT')
        $cleared = @('XIAOHU_HW_RT', 'VICTORY_HW_RT' | Where-Object { $said.Contains($_) -and -not "$($said[$_])".Trim() }).Count -gt 0
        if (-not $rt -and -not $cleared) { $rt = "$($rows['ray_tracing'])" }
        if (-not $rt) { $rt = if ((& $get @('XIAOHU_HW_RT_DEFAULT', 'VICTORY_HW_RT_DEFAULT')) -ne '0' -and $global:XiaohuNames.Card -match 'RTX 50') { '1' } else { '0' } }
        $dir = & $get @('XIAOHU_PIPELINE_CACHE_DIR', 'VICTORY_PIPELINE_CACHE_DIR')
        if (-not $dir) { $dir = "$($rows['pipeline_cache_dir'])" }
        if (-not $dir) { $dir = Join-Path "$($Env['XIAOHU_CACHE_DIR'])" 'pipelines' }
        $bvh = & $get @('XIAOHU_BVH_MISS', 'VICTORY_BVH_MISS')
        @{
            Dir = $dir
            Name = "rays=$(if ($rt -in '1', 'on') { 'on' } else { 'off' }) scrub=$(& $get @('XIAOHU_NAN_SCRUB'))/$(& $get @('VICTORY_NAN_SCRUB')) leave_out=$(& $get @('XIAOHU_LEAVE_OUT'))/$(& $get @('VICTORY_LEAVE_OUT')) glass=$(& $get @('XIAOHU_AMD_GLASS_PREPASS', 'VICTORY_AMD_GLASS_PREPASS')) bvh_miss=$(if ($bvh -eq '0') { '0' } else { '1' }) replace=$(& $get @('XIAOHU_SHADER_REPLACE', 'VICTORY_SHADER_REPLACE')) dxil=$(& $get @('XIAOHU_DXIL_OPT', 'VICTORY_DXIL_OPT'))"
        }
    }
    $n4070 = 'NVIDIA GeForce RTX 4070'; $n5070 = 'NVIDIA GeForce RTX 5070'; $amd = 'AMD Radeon RX 7800 XT'; $arc = 'Intel(R) Arc(TM) B580 Graphics'; $n4050 = 'NVIDIA GeForce RTX 4050 Laptop GPU'; $n1660 = 'NVIDIA GeForce GTX 1660'
    $glass = 'cad3ecfdcdcf2a7d'
    $rowsToRun = @()
    foreach ($card in $n4070, $n5070, $amd, $arc) {
        foreach ($ram in 16282, 32600) {
            foreach ($rt in 'unset', 'on', 'off') {
                $on = $rt -eq 'on' -or ($rt -eq 'unset' -and $card -eq $n5070 -and $ram -gt 20480)
                $rowsToRun += @{ Card = $card; Ram = $ram; What = "rays $rt"; File = $(if ($rt -eq 'unset') { '' } else { "VICTORY_HW_RT=$(if ($rt -eq 'on') { '1' } else { '0' })" })
                    Want = "rays=$(if ($on) { 'on' } else { 'off' }) scrub=/1 leave_out=/$(if ($card -eq $amd) { $glass }) *" }
            }
        }
    }
    $rowsToRun += @(
        @{ Card = $n5070; Ram = 16282; What = 'NAN_SCRUB off by its new name'; File = 'XIAOHU_NAN_SCRUB=0'; Want = 'rays=off scrub=0/1 *' }
        @{ Card = $amd; Ram = 32600; What = 'NAN_SCRUB off by its old name'; File = 'VICTORY_NAN_SCRUB=0'; Want = "rays=off scrub=/0 leave_out=/$glass *" }
        @{ Card = $n4070; Ram = 32600; What = 'NAN_SCRUB put back by an empty line'; File = 'VICTORY_NAN_SCRUB='; Want = 'rays=off scrub=/ *' }
        @{ Card = $n5070; Ram = 16282; What = 'rays on in settings.ini'; Ini = 'ray_tracing = on'; Want = 'rays=on scrub=/1 *' }
        @{ Card = $n5070; Ram = 32600; What = 'rays off in settings.ini'; Ini = 'ray_tracing = off'; Want = 'rays=off scrub=/1 *' }
        @{ Card = $n5070; Ram = 16282; What = 'mode 3 chosen in the launcher'; Launcher = "mode=3`r`nmode_chosen=1"; Want = 'rays=on *' }
        @{ Card = $n5070; Ram = 16282; What = 'mode=3 that came with the package'; Launcher = 'mode=3'; Want = 'rays=off *' }
        @{ Card = $n5070; Ram = 32600; What = 'the 16 GB profile chosen in the launcher'; Launcher = "mode=16`r`nmode_chosen=1"; Want = 'rays=off *' }
        @{ Card = $n4070; Ram = 32600; What = 'pipelines moved by a line'; File = "XIAOHU_PIPELINE_CACHE_DIR=$moved"; Dir = $moved; Want = '*' }
        @{ Card = $n4070; Ram = 32600; What = 'the cache moved by its new name, in quotes'; File = "XIAOHU_CACHE_DIR=`"$cache`""; Env = @{ VICTORY_CACHE_DIR = 'E:\another' }; Cache = $cache; Dir = (Join-Path $cache 'pipelines'); Want = '*' }
        @{ Card = $n4070; Ram = 32600; What = 'the cache moved by its old name'; File = "VICTORY_CACHE_DIR=$cache"; Cache = $cache; Dir = (Join-Path $cache 'pipelines'); Want = '*' }
        @{ Card = $arc; Ram = 16282; What = 'pipelines moved in settings.ini'; Ini = "pipeline_cache_dir = $moved"; Dir = $moved; Want = '*' }
        @{ Card = $n4070; Ram = 32600; What = 'old switches left in the window'; File = "XIAOHU_HW_RT=1`r`nXIAOHU_DXIL_OPT=0"; Env = @{ VICTORY_NAN_SCRUB = '0'; VICTORY_DXIL_OPT = '1'; VICTORY_LEAVE_OUT = '1111222233334444'; VICTORY_HW_RT = '0' }; Want = 'rays=on scrub=/1 leave_out=/ * dxil=0' }
        @{ Card = $amd; Ram = 32600; What = 'glass kept, a shader left out, replacements off'; File = "XIAOHU_AMD_GLASS_PREPASS=1`r`nXIAOHU_LEAVE_OUT=1111222233334444`r`nXIAOHU_SHADER_REPLACE=off`r`nVICTORY_BVH_MISS=0"; Want = 'rays=off scrub=/1 leave_out=1111222233334444/ glass=1 bvh_miss=0 replace=off dxil=' }
        # Start: what else the game must get ('' : nothing), and its command line.
        @{ Card = $n4070; Ram = 32600; What = 'mode 1'; Launcher = "mode=1`r`nmode_chosen=1"; Want = '*'
            Start = @{ VICTORY_NATIVE_1440P = '1'; VICTORY_MENU_RES = '1440'; VICTORY_FRAMEGEN = '1'; XIAOHU_UPSCALER_SCALE = '0.58'; __ARGS = '*--console series-x*' } }
        @{ Card = $arc; Ram = 32600; What = 'mode 1'; Launcher = "mode=1`r`nmode_chosen=1"; Want = '*'
            Start = @{ VICTORY_NATIVE_1440P = ''; VICTORY_MENU_RES = '1080'; VICTORY_MENU_CONSOLE = 'series-s'; __ARGS = '*--console series-s*' } }
        @{ Card = $arc; Ram = 32600; What = 'mode 2, 2560x1440 chosen in F1'; Launcher = "mode=2`r`nmode_chosen=1"; File = "VICTORY_MENU_RES=1440`r`nVICTORY_RESOLUTION=2560x1440"; Want = '*'
            Start = @{ VICTORY_NATIVE_1440P = ''; VICTORY_MENU_RES = '1440'; VICTORY_RESOLUTION = '2560x1440'; __ARGS = '*--console series-s*' } }
        @{ Card = $n4050; Ram = 32600; What = 'mode 1 with the 6 GB profile by hand'; Launcher = "mode=1`r`nmode_chosen=1"; File = 'XIAOHU_CARD6_PROFILE=1'; Want = '*'
            Start = @{ VICTORY_NATIVE_1440P = ''; VICTORY_MENU_RES = '1080'; VICTORY_FRAMEGEN = ''; VICTORY_MENU_FRAMEGEN = '0'; XIAOHU_UPSCALER_SCALE = '0.5'; XIAOHU_CARD6_PROFILE = '1'; __ARGS = '*--console series-s*' } }
        @{ Card = $n4050; Ram = 32600; What = 'the 6 GB profile, and what the player named'; File = "VICTORY_CARD6_PROFILE=1`r`nVICTORY_MENU_CONSOLE=series-x`r`nVICTORY_MENU_FRAMEGEN=2`r`nXIAOHU_UPSCALER_SCALE=0.67"; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = '1'; VICTORY_FRAMEGEN_X = '2'; XIAOHU_UPSCALER_SCALE = '0.67'; __ARGS = '*--console series-x*' } }
        @{ Card = $n4070; Shown = $amd; Ram = 32600; What = 'the other card by its new name'; File = "XIAOHU_ADAPTER=$amd"; Env = @{ VICTORY_ADAPTER = $n4070 }; Want = "rays=off scrub=/1 leave_out=/$glass *"
            Start = @{ VICTORY_DLSS = ''; VICTORY_PC_FSR = '1' } }
        # Frame generation saved in F1: 3x and 4x start as 2x where FSR makes it. With XIAOHU_FG_SAVED_X and the generator on
        # automatic they come back as they were.
        @{ Card = $amd; Ram = 32600; What = 'frame generation 3x, generator automatic, as in 3.6'; File = "VICTORY_MENU_FRAMEGEN=3`r`nVICTORY_MENU_FG_TYPE=auto"; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = ''; VICTORY_FRAMEGEN_X = '2'; VICTORY_MENU_FRAMEGEN = '2'; VICTORY_MENU_FG_TYPE = 'fsr4' } }
        @{ Card = $n1660; Ram = 32600; What = 'frame generation 4x, generator automatic, as in 3.6'; File = 'VICTORY_MENU_FRAMEGEN=4'; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = ''; VICTORY_FRAMEGEN_X = '2'; VICTORY_MENU_FRAMEGEN = '2' } }
        @{ Card = $amd; Ram = 32600; What = 'frame generation 3x, generator automatic'; File = "XIAOHU_FG_SAVED_X=1`r`nVICTORY_MENU_FRAMEGEN=3`r`nVICTORY_MENU_FG_TYPE=auto"; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = '1'; VICTORY_FRAMEGEN_X = '3'; VICTORY_FSR_FRAMEGEN = '4'; VICTORY_PC_FSR = '1'; VICTORY_MENU_FRAMEGEN = '3'; VICTORY_MENU_FG_TYPE = 'auto' } }
        @{ Card = $arc; Ram = 32600; What = 'frame generation 4x, no generator named'; File = "XIAOHU_FG_SAVED_X=1`r`nVICTORY_MENU_FRAMEGEN=4"; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = '1'; VICTORY_FRAMEGEN_X = '4'; VICTORY_FSR_FRAMEGEN = '1'; VICTORY_PC_FSR = '1'; VICTORY_MENU_FRAMEGEN = '4'; VICTORY_MENU_FG_TYPE = 'auto' } }
        @{ Card = $amd; Ram = 32600; What = 'frame generation 3x, FSR by name'; File = "XIAOHU_FG_SAVED_X=1`r`nVICTORY_MENU_FRAMEGEN=3`r`nVICTORY_MENU_FG_TYPE=fsr"; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = ''; VICTORY_FRAMEGEN_X = '2'; VICTORY_MENU_FRAMEGEN = '2'; VICTORY_MENU_FG_TYPE = 'fsr4' } }
        @{ Card = $amd; Ram = 32600; What = 'frame generation 2x, generator automatic'; File = "VICTORY_MENU_FRAMEGEN=2`r`nVICTORY_MENU_FG_TYPE=auto"; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = ''; VICTORY_FRAMEGEN_X = '2'; VICTORY_MENU_FRAMEGEN = '2'; VICTORY_MENU_FG_TYPE = 'fsr4' } }
        @{ Card = $arc; Ram = 32600; What = 'frame generation 3x, XIAOHU_FG_SAVED_X=0'; File = "VICTORY_MENU_FRAMEGEN=3`r`nXIAOHU_FG_SAVED_X=0"; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = ''; VICTORY_FRAMEGEN_X = '2'; VICTORY_MENU_FRAMEGEN = '2'; VICTORY_MENU_FG_TYPE = 'fsr4' } }
        @{ Card = $amd; Ram = 32600; Hz = 60; What = 'frame generation 3x, generator automatic, 60 Hz'; File = "XIAOHU_FG_SAVED_X=1`r`nVICTORY_MENU_FRAMEGEN=3`r`nVICTORY_MENU_FG_TYPE=auto"; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = ''; VICTORY_FRAMEGEN_X = '2'; VICTORY_MENU_FRAMEGEN = '2'; VICTORY_MENU_FG_TYPE = 'fsr4' } }
        @{ Card = $n1660; Ram = 32600; What = 'frame generation 4x, generator automatic'; File = "XIAOHU_FG_SAVED_X=1`r`nVICTORY_MENU_FRAMEGEN=4"; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = '1'; VICTORY_FRAMEGEN_X = '4'; VICTORY_PC_FSR = '1'; VICTORY_MENU_FRAMEGEN = '4'; VICTORY_MENU_FG_TYPE = 'auto' } }
        @{ Card = $n4070; Ram = 32600; What = 'frame generation 2x with DLSS'; File = "VICTORY_MENU_FRAMEGEN=2`r`nVICTORY_MENU_FG_TYPE=dlss"; Want = '*'
            Start = @{ VICTORY_FRAMEGEN = '1'; VICTORY_FRAMEGEN_X = '2'; VICTORY_FSR_FRAMEGEN = ''; VICTORY_MENU_FRAMEGEN = '2'; VICTORY_MENU_FG_TYPE = 'dlss' } }
        @{ Card = $n4070; Ram = 32600; What = 'common shaders prepared, no list yet'; Choice = 'common'; NoList = $true; Want = '*'; Start = @{ XIAOHU_TWO_TIER = ''; XIAOHU_COMMON_PIPELINES = '' } }
        @{ Card = $n4070; Ram = 32600; What = 'all shaders asked for, no list yet'; Choice = 'all'; NoList = $true; Want = '*'; Start = @{ XIAOHU_TWO_TIER = '0' } }
    )
    $before = @{}; Get-ChildItem Env: | ForEach-Object { $before[$_.Name] = $_.Value }
    $cleanEnv = {
        foreach ($v in @(Get-ChildItem Env:)) { if (-not $before.ContainsKey($v.Name) -or $v.Name -match '^(?:XIAOHU|VICTORY|GTA6)_') { Remove-Item -LiteralPath "Env:$($v.Name)" -ErrorAction SilentlyContinue } }
    }
    $wasOwn = $global:XiaohuOwnFrameGen; $wasExit = $global:LASTEXITCODE; $wasPref = $ErrorActionPreference
    $global:XiaohuNames = @{ Box = $box; NameOf = $nameOf; Card = ''; Ram = 0; Seen = $null }
    $run = { param([string]$Script, [hashtable]$With) $global:XiaohuNames.Seen = $null; & (Join-Path $box "scripts\$Script") @With *> $null; $global:XiaohuNames.Seen }
    try {
        foreach ($r in $rowsToRun) {
            $global:XiaohuNames.Card = $r.Card; $global:XiaohuNames.Ram = $r.Ram; $global:XiaohuNames.Hz = $(if ($r.Hz) { $r.Hz } else { 144 })
            $dir = if ($r.Dir) { $r.Dir } else { $usual }
            foreach ($d in $local, $moved, $cache) { Remove-Item -LiteralPath $d -Recurse -Force -ErrorAction SilentlyContinue }
            New-Item -ItemType Directory -Force $iniDir, (Join-Path $local 'Temp'), $dir | Out-Null
            foreach ($f in @(@($file, $r.File), @((Join-Path $box $IniName), $r.Launcher))) { if ($f[1]) { [IO.File]::WriteAllText($f[0], "$($f[1])`r`n", $utf8) } else { Remove-Item -LiteralPath $f[0] -ErrorAction SilentlyContinue } }
            if ($r.Ini) { [IO.File]::WriteAllText($ini, "[picture]`r`n$($r.Ini)`r`n", $utf8) }
            # The pipelines are there already: the start must see them where they lie.
            if (-not $r.NoList) { [IO.File]::WriteAllText((Join-Path $dir 'created-pipelines.bin'), 'x', $utf8) }
            $launcher = Read-LauncherIni $box
            $mode = if (Test-SavedModeChoice $launcher) { $launcher['mode'] } else { Get-RecommendedMode $r.Ram $r.Card 12282 8 }
            $seen = [ordered]@{}
            foreach ($way in 'game', 'window', 'PREPARE-SHADERS.cmd', 'PLAY_FRAMEGEN.cmd preload') {
                & $cleanEnv
                $env:LOCALAPPDATA = $local; $env:TEMP = Join-Path $local 'Temp'; $env:TMP = $env:TEMP
                foreach ($k in 'XIAOHU_AUTO_PROFILE', 'VICTORY_DRIVER_ADVICE_SHOWN', 'VICTORY_NO_NV_HEAP_AUTO') { Set-Item "Env:$k" $(if ($k -eq 'XIAOHU_AUTO_PROFILE') { '0' } else { '1' }) }
                if ($r.Env) { foreach ($k in $r.Env.Keys) { Set-Item "Env:$k" $r.Env[$k] } }
                $got = switch ($way) {
                    'game' {
                        $env:VICTORY_PREBUILD_HANDLED = '1'; $env:VICTORY_PREBUILD_MODE = $(if ($r.Choice) { $r.Choice } else { 'all' })
                        $with = @{ GameDir = $game; NoBackup = $true }
                        if ($mode -eq '16') { $with.Ram16 = $true } else { $with.Mode = $mode }
                        & $run 'play-gta6-framegen.ps1' $with
                    }
                    'window' {
                        $psi = New-Object Diagnostics.ProcessStartInfo($env:ComSpec, '/c exit')
                        $psi.EnvironmentVariables['XIAOHU_CACHE_DIR'] = $(if ($r.Cache) { $r.Cache } else { Join-Path $local 'victory\cache' })
                        Set-ShaderKeyEnv $psi $file $box -Ram16:($mode -eq '16') -GpuName $(if ($r.Shown) { $r.Shown } else { $r.Card })
                        $h = @{}; foreach ($k in $psi.EnvironmentVariables.Keys) { $h[$k] = $psi.EnvironmentVariables[$k] }
                        $h
                    }
                    'PREPARE-SHADERS.cmd' { & $run 'prepare-shaders.ps1' @{ GameDir = $game; Yes = $true } }
                    default { & $run 'play-gta6-framegen.ps1' @{ GameDir = $game; PreloadOnly = $true } }
                }
                $seen[$way] = $got
                $row = "$($r.Card), $([Math]::Round($r.Ram / 1024)) GB, $($r.What), ${way}"
                if (-not $got) { $wrong += "${row}: victory.exe was not started"; continue }
                $name = & $nameOf $got
                [void]$Table.Add(@{ Row = $r; Way = $way; Env = $got; Name = $name.Name; Dir = $name.Dir })
                if ($name.Name -notlike $r.Want) { $wrong += "${row}: '$($name.Name)' instead of '$($r.Want)'" }
                if ($seen['game'] -and $name.Name -cne (& $nameOf $seen['game']).Name) { $wrong += "${row}: '$($name.Name)', the game '$((& $nameOf $seen['game']).Name)'" }
                if ($name.Dir -ne $dir) { $wrong += "${row}: pipelines in '$($name.Dir)' instead of '$dir'" }
                if ($way -eq 'game' -and -not $r.NoList -and $got['XIAOHU_TWO_TIER']) { $wrong += "${row}: the pipelines on the disk were not seen" }
                if ($way -eq 'game' -and $r.Start) {
                    foreach ($k in $r.Start.Keys) { if ("$($got[$k])" -notlike $r.Start[$k]) { $wrong += "${row}: $k is '$($got[$k])' instead of '$($r.Start[$k])'" } }
                }
                if ($way -like 'P*' -and -not $r.NoList) {
                    $stamp = Join-Path $dir 'preloaded-keys.txt'
                    if (-not (Test-Path -LiteralPath $stamp)) { $wrong += "${row}: no stamp beside the pipelines" } else { Remove-Item -LiteralPath $stamp }
                }
                if ($dir -ne $usual -and (Test-Path -LiteralPath $usual)) { $wrong += "${row}: a folder of pipelines was made in the usual place too" }
            }
        }
    } finally {
        & $cleanEnv
        foreach ($k in $before.Keys) { [Environment]::SetEnvironmentVariable($k, $before[$k]) }
        $global:XiaohuOwnFrameGen = $wasOwn; $global:LASTEXITCODE = $wasExit; $ErrorActionPreference = $wasPref
        Remove-Variable -Name XiaohuNames -Scope Global -ErrorAction SilentlyContinue
    }
    return $wrong
}

# What the window itself does before a start, tested without the window: the parts of this file that are only read after the
# headless test has ended are taken from the file's text and run with stand-ins. Returns rows of What and Wrong ('' : right).
function Test-WindowStart([string]$Root) {
    $utf8 = New-Object Text.UTF8Encoding($false)
    $tk = $null; $er = $null
    $parts = [System.Management.Automation.Language.Parser]::ParseFile($PSCommandPath, [ref]$tk, [ref]$er).EndBlock.Statements
    $part = {
        param([string]$Name)
        foreach ($s in $parts) {
            if ($s -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $s.Name -eq $Name) { return [scriptblock]::Create($s.Extent.Text) }
            if ($s -is [System.Management.Automation.Language.AssignmentStatementAst] -and $s.Left.Extent.Text -eq $Name) { return [scriptblock]::Create($s.Extent.Text) }
        }
    }
    $row = { param([string]$What, $Got, $Want) @{ What = $What; Wrong = $(if ("$Got" -cne "$Want") { "'$Got' instead of '$Want'" } else { '' }) } }

    # Play: what is built already is told to the start.
    . (& $part 'Start-Game')
    $told = @{}
    $wasStatus = $script:ShaderStatus
    try {
        function Confirm-ClearLeftoverGameProcesses { $true }
        function Save-Mode { }
        function Save-RenderScale { }
        function Save-FlipCover { }
        function Test-ShaderStatusFitsMode { $true }
        function Get-SavedPrebuildChoice { $told.Saved }
        function Start-PrebuildOverlay([string]$Choice) { $told.Got = "build $Choice" }
        function Start-GameNow([switch]$PrebuildHandled, [string]$PrebuildMode) { $told.Got = "start $PrebuildMode" }
        foreach ($c in @('used', 'common', 'start common'), @('all', 'common', 'start all'), @('all', 'ask', 'start all'), @('used', 'all', 'build all'), @('none', 'now', 'start now')) {
            $script:ShaderStatus = @{ PrebuildScope = $c[0]; WarmCount = 8600; ListedTotal = 0; V3Listed = 0; DriverChanged = $false }
            $told.Saved = $c[1]; $told.Got = ''
            Start-Game
            & $row "Play with '$($c[0])' built and '$($c[1])' remembered: $($c[2])" $told.Got $c[2]
        }
    } finally { $script:ShaderStatus = $wasStatus }

    # Prepare shaders now: Windows' own reading of the command line.
    . (& $part 'Get-PrepareArguments')
    if (-not ('XiaohuArgv' -as [type])) {
        Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public static class XiaohuArgv {
[DllImport("shell32.dll", CharSet = CharSet.Unicode)] static extern IntPtr CommandLineToArgvW(string line, out int count);
[DllImport("kernel32.dll")] static extern IntPtr LocalFree(IntPtr p);
public static string[] Split(string line) { int n; IntPtr p = CommandLineToArgvW(line, out n); var a = new string[n];
for (int i = 0; i < n; i++) a[i] = Marshal.PtrToStringUni(Marshal.ReadIntPtr(p, i * IntPtr.Size)); LocalFree(p); return a; } }'
    }
    foreach ($d in 'D:\GTA VI', 'D:\GTA VI\', 'E:\', 'D:\GTA VI\\') {
        $argv = [XiaohuArgv]::Split("victory.exe $(Get-PrepareArguments $d 'C:\a b\c.flag')")
        & $row "Prepare shaders now with the game in $d" ($argv -join '|') "victory.exe|preload|$d|--used|--cancel-file|C:\a b\c.flag"
    }

    # The Settings page of a release whose victory.exe was taken away, and of a source tree.
    . (& $part 'Start-F1SchemaLoad')
    $f1Told = @{}
    $f1Exe = $script:F1SchemaTriedExe
    $f1Box = Join-Path $Root 'settings without a program'; New-Item -ItemType Directory -Force (Join-Path $f1Box 'RELEASE') | Out-Null
    $f1Got = & {
        function Resolve-VictoryBinary { '' }
        function Show-F1Unavailable([string]$Reason) { $f1Told.Reason = $Reason }
        $repo = $f1Box
        Start-F1SchemaLoad; $f1Told.Reason -like '*build or extract*'
        [IO.File]::WriteAllText((Join-Path $f1Box 'RELEASE\MANIFEST.txt'), "# Xiaohu`n", $utf8)
        Start-F1SchemaLoad; $f1Told.Reason -ceq (Get-StartText 'exe_missing')
    }
    $script:F1SchemaTriedExe = $f1Exe
    & $row 'the Settings page tells a release without victory.exe to look in the quarantine, a source tree to build' ($f1Got -join ',') 'True,True'
    # Whatever a button saves in this folder: a refusal is told as one.
    $raw = [regex]::Matches([IO.File]::ReadAllText($PSCommandPath), '"(?:Not saved|Not reset|Not moved|Could not save [^":$]+|Could not write [^":$]+): \$\(\$_\.Exception').Count
    & $row 'no button that saves in this folder answers with Windows'' bare words' $raw 0

    # This PC: the card, the folders and the program the game is started with.
    $box = Join-Path $Root 'this pc'; $sdk = Join-Path $box 'my dlss'; $exe = Join-Path $box 'target\release\victory.exe'; $file = Join-Path $box $SettingsName
    New-Item -ItemType Directory -Force (Join-Path $box 'scripts'), (Join-Path $box 'target\release'), (Join-Path $box 'game'), (Join-Path $box 'local'), $sdk | Out-Null
    foreach ($f in $exe, (Join-Path $box 'game\game_scarlett_master.exe'), (Join-Path $box 'game\shaders.rpf'), (Join-Path $sdk 'nvngx_dlss.dll'), (Join-Path $sdk 'sl.interposer.dll')) { [IO.File]::WriteAllText($f, 'x', $utf8) }
    [IO.File]::WriteAllText((Join-Path $box 'game_dir.txt'), (Join-Path $box 'game'), $utf8)
    [IO.File]::WriteAllText((Join-Path $box 'scripts\cpu-check.ps1'), "exit 0`r`n", $utf8)
    [IO.File]::WriteAllText((Join-Path $box 'scripts\launch-checks.ps1'), [IO.File]::ReadAllText((Join-Path $scripts 'launch-checks.ps1')) + @'

function Get-SelectedCard([string]$Named) { [pscustomobject]@{ Name = "GeForce $Named"; DedicatedMB = [int64]12282; DriverVersion = ''; IsIntegrated = $false } }
function Get-LaunchReadings { @{ RamMB = [int64]32600; CommitMB = [int64]90000; WindowsBuild = 26100; PageDrives = @(); DataDrive = ''; GameDrive = ''; FreeMB = @{}; Hags = 'on' } }
function Get-CimInstance { }
function Get-ShaderCacheStatus { }
function Get-NvidiaShaderHeapStatus([string]$VictoryExe) { @{ NeedsFix = $false; Exe = $VictoryExe } }
function Get-CacheDriveSsdStatus([string]$Dir) { @{ IsSsd = $true; Reason = $Dir } }
'@, $utf8)
    $names = 'XIAOHU_ADAPTER', 'VICTORY_ADAPTER', 'XIAOHU_CACHE_DIR', 'VICTORY_CACHE_DIR', 'XIAOHU_PIPELINE_CACHE_DIR', 'VICTORY_PIPELINE_CACHE_DIR', 'XIAOHU_DLSS_PATH', 'VICTORY_STREAMLINE_DIR', 'XIAOHU_STABLE_PATH', 'VICTORY_STABLE_PATH', 'VICTORY_HOME', 'LOCALAPPDATA'
    $was = @{}; foreach ($n in $names) { $was[$n] = [Environment]::GetEnvironmentVariable($n); [Environment]::SetEnvironmentVariable($n, $null) }
    $env:LOCALAPPDATA = Join-Path $box 'local'
    $link = Join-Path $env:LOCALAPPDATA 'victory-run'
    try {
        . (& $part '$ReadPc')
        # As Notepad saves it: with a mark in front, and paths in quotes.
        [IO.File]::WriteAllText($file, "XIAOHU_ADAPTER=RTX 4070`r`nVICTORY_ADAPTER=RTX 3050`r`nXIAOHU_CACHE_DIR=`"D:\my cache`"`r`nXIAOHU_DLSS_PATH=`"$sdk`"`r`n", (New-Object Text.UTF8Encoding($true)))
        $env:VICTORY_ADAPTER = 'RTX 2060'
        $pc = & $ReadPc (Join-Path $box 'scripts') $box $file $exe
        & $row 'This PC reads the card and the folders under their new names, with a mark and quotes' "$($pc.GpuName)|$($pc.Dlss)|$($pc.CacheSsd.Reason)|$($pc.NvHeap.Exe)" "GeForce RTX 4070|True|D:\my cache\pipelines|$exe"
        [IO.File]::WriteAllText($file, "VICTORY_ADAPTER=RTX 3050`r`n", $utf8)
        $env:XIAOHU_STABLE_PATH = 'auto'
        $pc = & $ReadPc (Join-Path $box 'scripts') $box $file $exe
        & $row 'This PC reads the old name too, and the NVIDIA profile of the program that is started (XIAOHU_STABLE_PATH=auto)' "$($pc.GpuName)|$($pc.Dlss)|$($pc.NvHeap.Exe)" "GeForce RTX 3050|False|$(Join-Path $link 'target\release\victory.exe')"
        # The window's look at what is built takes the cache folder the game is given.
        function Get-ShaderKey { @{ Hash = ''; Error = 'test' } }
        $env:VICTORY_CACHE_DIR = 'E:\old window'
        $at = foreach ($c in @('XIAOHU_CACHE_DIR="D:\new"', ''), @("XIAOHU_CACHE_DIR=D:\new`r`nVICTORY_CACHE_DIR=D:\old", ''), @('VICTORY_CACHE_DIR=D:\old', ''), @('VICTORY_CACHE_DIR=D:\old', 'D:\asked'), @('XIAOHU_CACHE_DIR=', '')) {
            [IO.File]::WriteAllText($file, "$($c[0])`r`n", $utf8)
            (Get-ShaderCacheStatus -Repo $box -SettingsFile $file -CacheNamed $c[1]).CacheDir
        }
        & $row 'the shader status looks into the cache folder of the game' ($at -join '|') 'D:\new|D:\new|D:\old|D:\asked|E:\old window'
        $order = foreach ($c in @(@{}, ''), @(@{ VICTORY_ADAPTER = 'file' }, 'old file'), @(@{ VICTORY_ADAPTER = 'file'; XIAOHU_ADAPTER = ' ' }, 'blank')) { Get-NamedLine 'ADAPTER' $c[0] }
        $env:XIAOHU_ADAPTER = 'window'
        & $row 'the named card: new name before old, file before window' "$($order -join ',')|$(Get-NamedLine 'ADAPTER' @{ VICTORY_ADAPTER = 'file' })|$(Get-NamedLine 'ADAPTER' @{ XIAOHU_ADAPTER = 'file' })|$(Get-NamedLine 'ADAPTER' @{} @{ XIAOHU_ADAPTER = 'more' })" 'RTX 2060,file,file|window|file|more'
    } finally {
        if (Test-Path -LiteralPath $link) { [IO.Directory]::Delete($link) }
        foreach ($n in $names) { [Environment]::SetEnvironmentVariable($n, $was[$n]) }
    }
    # Reset without a language file to read.
    . (& $part 'Set-ResetTexts')
    $wasTexts = $script:ResetTexts
    $ui = @{ SetResetTitle = @{ Text = '' }; SetReset = @{ Content = '' }; SetResetAbout = @{ Text = '' } }
    Set-ResetTexts @{ Tag = 'en'; Messages = @{} }
    & $row 'Reset has its words without a language file' "$($ui.SetResetTitle.Text)|$($ui.SetReset.Content)|$($ui.SetResetAbout.Text)|$($script:ResetTexts.ask)" "$($ResetEnglish.title)|$($ResetEnglish.title)|$($ResetEnglish.about)|$($ResetEnglish.ask)"
    $script:ResetTexts = $wasTexts
    $fix = @($parts | Where-Object { $_.Extent.Text.StartsWith('$ui.NvHeapFixBtn.Add_Click(') })
    & $row 'the button that mends the NVIDIA profile takes the same program' ($fix.Count -eq 1 -and $fix[0].Extent.Text.Contains('(Test-StablePathEnabled -Repo $repo)')) $true
}

# ---- A controller in this window --------------------------------------------------------------------------------
# D-pad or left stick: move. A: choose. B: back. LB and RB: the page before and after. Right stick: scroll. Read only
# while this window is in front. Without a controller XInput is not even loaded: Windows notes at each driver how many
# devices it has now, and only those four numbers are looked at, every 3 seconds.

$PadBits = [ordered]@{ Up = 1; Down = 2; Left = 4; Right = 8; Prev = 0x100; Next = 0x200; Choose = 0x1000; Back = 0x2000; ScrollUp = 0x10000; ScrollDown = 0x20000 }
$PadRepeats = 'Up', 'Down', 'Left', 'Right'
$PadCode = 'using System; using System.Runtime.InteropServices; using System.Threading; public static class XiaohuPad {
[DllImport("xinput1_4.dll")] static extern uint XInputGetState(uint slot, [In, Out] byte[] state);
// The buttons held (XInput''s bits, the left stick past half way as the D-pad, the right one as 0x10000 and 0x20000); -1: no controller.
public static int Held(int slot) { var s = new byte[16]; if (XInputGetState((uint)slot, s) != 0) return -1; return Bits(s); }
public static int Bits(byte[] s) { int b = BitConverter.ToUInt16(s, 4), x = BitConverter.ToInt16(s, 8), y = BitConverter.ToInt16(s, 10), r = BitConverter.ToInt16(s, 14);
if (y > 16384) b |= 1; else if (y < -16384) b |= 2; if (x < -16384) b |= 4; else if (x > 16384) b |= 8;
if (r > 16384) b |= 0x10000; else if (r < -16384) b |= 0x20000; return b; }
public static int Find() { for (int i = 0; i < 4; i++) if (Held(i) >= 0) return i; return -1; }
// The same on a thread of the pool: XInput is slow about places without a controller. Found has the answer afterwards.
public static volatile int Found = -1;
public static void Look() { Found = -1; ThreadPool.QueueUserWorkItem(delegate { Found = Find(); }); } }'

# XIAOHU_LAUNCHER_PAD=0 (alias VICTORY_LAUNCHER_PAD), as a Windows variable: a controller does nothing here.
function Test-LauncherPad {
    $said = if ("$($env:XIAOHU_LAUNCHER_PAD)".Trim()) { $env:XIAOHU_LAUNCHER_PAD } else { "$($env:VICTORY_LAUNCHER_PAD)" }
    return $said.Trim().Trim('"') -notin '0', 'off', 'false', 'no'
}

# Whether one of Windows' drivers for controllers XInput can read has a device now: of the Xbox 360 kind (also those
# Steam and DS4Windows make), the Xbox One kind by cable or adapter, and by Bluetooth. An adapter counts without a
# controller too. Reads the registry alone: the key Enum is there only while the driver has a device.
function Test-PadListed([string[]]$Drivers = @('xusb22', 'xusb21', 'xboxgip', 'xinputhid')) {
    foreach ($driver in $Drivers) {
        try {
            $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey("SYSTEM\CurrentControlSet\Services\$driver\Enum")
            if (-not $key) { continue }
            try { if ([int]$key.GetValue('Count', 0) -gt 0) { return $true } } finally { $key.Dispose() }
        } catch { }
    }
    return $false
}

# One look for a controller while none is read. $Start compiles the part above, once and not on this thread, and looks
# itself the first time. Returns the seconds until the next step.
function Step-PadSearch($Pad, [bool]$Listed, [scriptblock]$Start) {
    if ($Pad.Asked) {
        $Pad.Asked = $false
        $Pad.Slot = [int]$Pad.Api::Found
        $Pad.State.Held = -1
        return $(if ($Pad.Slot -ge 0) { 0.04 } else { 3 })
    }
    if (-not $Listed -or $Pad.Starting) { return 3 }
    if (-not $Pad.Api) { $Pad.Starting = $true; [void](& $Start); return 3 }
    $Pad.Api::Look()
    $Pad.Asked = $true
    return 0.3
}

# What was pressed since the last look: the names of $PadBits. A direction held goes on after 400 ms, every 120 ms.
# Held = -1 as "before": all counts as held, so what is down when the window comes to the front is no press.
function Read-PadPresses($State, [int]$Held, [datetime]$Now) {
    $first = $State.Held -lt 0
    $fresh = if ($first) { 0 } else { $Held -band (-bnot $State.Held) }
    $State.Held = $Held
    foreach ($name in $PadBits.Keys) {
        $bit = $PadBits[$name]
        if (-not ($Held -band $bit)) { if ($State.Repeat -eq $name) { $State.Repeat = '' }; continue }
        if ($name -like 'Scroll*') { if (-not $first) { $name }; continue }
        if ($fresh -band $bit) {
            if ($PadRepeats -contains $name) { $State.Repeat = $name; $State.At = $Now.AddMilliseconds(400) }
            $name
        } elseif ($State.Repeat -eq $name -and $Now -ge $State.At) {
            $State.At = $Now.AddMilliseconds(120)
            $name
        }
    }
}

# Moves the focus from an element. False: there is nothing in that direction.
function Move-PadFocus($From, [string]$Way) {
    $ask = New-Object Windows.Input.TraversalRequest([Windows.Input.FocusNavigationDirection]$Way)
    [void]$From.MoveFocus($ask)
    if ([Windows.Input.Keyboard]::FocusedElement -eq $From) {
        # A grid of cards keeps the arrow keys to itself. The Tab key leaves it, and a controller has none.
        $kept = @()
        try {
            for ($at = [Windows.Media.VisualTreeHelper]::GetParent($From); $at; $at = [Windows.Media.VisualTreeHelper]::GetParent($at)) {
                if ([Windows.Input.KeyboardNavigation]::GetDirectionalNavigation($at) -ne 'Contained') { continue }
                $kept += $at
                [Windows.Input.KeyboardNavigation]::SetDirectionalNavigation($at, 'Continue')
            }
            if ($kept.Count) { [void]$From.MoveFocus($ask) }
        } finally { foreach ($at in $kept) { [Windows.Input.KeyboardNavigation]::SetDirectionalNavigation($at, 'Contained') } }
    }
    $to = [Windows.Input.Keyboard]::FocusedElement
    if ($to -is [Windows.FrameworkElement]) { $to.BringIntoView() }
    return $to -ne $From
}

# The drop-down list that is open around the focus, if one is.
function Get-PadOpenList($At) {
    if ($At -is [Windows.Controls.ComboBoxItem]) { $At = [Windows.Controls.ItemsControl]::ItemsControlFromItemContainer($At) }
    if ($At -is [Windows.Controls.ComboBox] -and $At.IsDropDownOpen) { return $At }
}

# A key for one element of this window alone. Windows and other programs see nothing of it.
function Send-PadKey($To, [string]$Key) {
    $source = [Windows.PresentationSource]::FromVisual($To)
    if (-not $source) { return }
    $e = New-Object Windows.Input.KeyEventArgs([Windows.Input.Keyboard]::PrimaryDevice, $source, 0, [Windows.Input.Key]$Key)
    $e.RoutedEvent = [Windows.Input.Keyboard]::KeyDownEvent
    $To.RaiseEvent($e)
}

# One press. $Room: what the focus may not leave (the window, or the question over it). True: done here; false: the
# caller's (B with nothing open, a page further, a scroll).
function Invoke-PadPress([string]$Press, $Room) {
    $at = [Windows.Input.Keyboard]::FocusedElement
    $list = Get-PadOpenList $at
    if ($list) {
        $key = @{ Up = 'Up'; Down = 'Down'; Choose = 'Enter'; Back = 'Escape' }[$Press]
        if ($key) { Send-PadKey $list $key }
        return $true
    }
    if ($Press -notin 'Up', 'Down', 'Left', 'Right', 'Choose') { return $false }
    if (-not ($at -is [Windows.UIElement]) -or -not ($at -eq $Room -or $Room.IsAncestorOf($at))) {
        [void]$Room.MoveFocus((New-Object Windows.Input.TraversalRequest([Windows.Input.FocusNavigationDirection]::First)))
        return $true
    }
    if ($Press -ne 'Choose') {
        if ((Move-PadFocus $at $Press) -and -not $Room.IsAncestorOf([Windows.Input.Keyboard]::FocusedElement)) { [void]$at.Focus() }
        return $true
    }
    if ($at -is [Windows.Controls.ComboBox]) { $at.IsDropDownOpen = $true }
    elseif ($at -is [Windows.Controls.Primitives.ButtonBase] -and $at.IsEnabled) {
        # What a click does, for every kind of button; the method is not public.
        [void][Windows.Controls.Primitives.ButtonBase].GetMethod('OnClick', [Reflection.BindingFlags]'Instance, NonPublic').Invoke($at, $null)
    }
    return $true
}

# The self-test of the part above. Its window is never shown and takes no focus from another program.
function Test-PadParts([scriptblock]$check) {
    $s = @{ Held = -1; Repeat = ''; At = [datetime]::MinValue }
    $t = [datetime]'2026-01-01'
    $said = { param([int]$Held, [int]$Ms) @(Read-PadPresses $s $Held $t.AddMilliseconds($Ms)) -join ',' }
    & $check (((& $said 0x1000 0), (& $said 0x1000 40), (& $said 0 80), (& $said 0x1000 120), (& $said 0x1000 900)) -join '|' -ceq '|||Choose|') 'controller: A held as the window comes to the front is no press, the next A is one, and only one'
    & $check (((& $said 2 1000), (& $said 2 1390), (& $said 2 1400), (& $said 2 1500), (& $said 2 1520), (& $said 0 1530), (& $said 2 1540)) -join '|' -ceq 'Down||Down||Down||Down') 'controller: a direction held goes on after 400 ms, every 120 ms'

    $was = $env:XIAOHU_LAUNCHER_PAD, $env:VICTORY_LAUNCHER_PAD
    try {
        $got = foreach ($v in @($null, $null), @('0', $null), @($null, 'off'), @('1', '0')) { $env:XIAOHU_LAUNCHER_PAD = $v[0]; $env:VICTORY_LAUNCHER_PAD = $v[1]; Test-LauncherPad }
        & $check (($got -join ',') -eq 'True,False,False,True') 'XIAOHU_LAUNCHER_PAD=0 leaves controllers alone, unset does not'
    } finally { $env:XIAOHU_LAUNCHER_PAD = $was[0]; $env:VICTORY_LAUNCHER_PAD = $was[1] }
    # Every PC has a disk: the way a driver's devices are read is that of the Windows this runs on.
    & $check ((Test-PadListed @('no such driver', 'disk')) -and -not (Test-PadListed @('no such driver'))) 'controller: Windows says of a driver whether it has a device now'
    $listed = [Diagnostics.Stopwatch]::StartNew(); foreach ($i in 1..100) { [void](Test-PadListed) }; $listed.Stop()
    & $check ($listed.ElapsedMilliseconds -lt 2000) "controller: a look for one takes $([Math]::Round($listed.Elapsed.TotalMilliseconds / 100, 2)) ms"

    if ([Threading.Thread]::CurrentThread.GetApartmentState() -ne 'STA') { Write-Host 'skipped: the controller in a window (needs -STA)'; return }
    Add-Type -AssemblyName PresentationFramework, PresentationCore, WindowsBase
    if (-not ('XiaohuPad' -as [type])) { Add-Type -TypeDefinition $PadCode }
    # From the list to the first press, with an XInput that has a controller on its third place from the second look on.
    if (-not ('XiaohuPadTest' -as [type])) { Add-Type -TypeDefinition 'public static class XiaohuPadTest { public static int Found = -1, Looks; public static void Look() { if (++Looks > 1) Found = 2; } }' }
    $pad = @{ Api = $null; Slot = -1; Starting = $false; Asked = $false; State = @{ Held = 5; Repeat = ''; At = $t } }
    $started = New-Object System.Collections.ArrayList
    $start = { $started.Add(1) }
    $steps = @((Step-PadSearch $pad $false $start), (Step-PadSearch $pad $true $start), (Step-PadSearch $pad $true $start))
    $pad.Api = [XiaohuPadTest]; $pad.Starting = $false
    $steps += foreach ($i in 1..4) { Step-PadSearch $pad $true $start }
    & $check (($steps -join ' ') -eq (@(3, 3, 3, 0.3, 3, 0.3, 0.04) -join ' ') -and $started.Count -eq 1 -and $pad.Slot -eq 2 -and $pad.State.Held -eq -1) "controller: listed, looked for and found, compiled once ($($steps -join ' '))"
    $raw = New-Object byte[] 16
    $raw[5] = 0x10; $raw[11] = 0x80; $raw[15] = 0x7F
    & $check ([XiaohuPad]::Bits($raw) -eq (0x1000 -bor 2 -bor 0x10000)) 'controller: A, the left stick down and the right one up are read out of the state'
    $source = $null
    try {
        $source = New-Object Windows.Interop.HwndSource((New-Object Windows.Interop.HwndSourceParameters('xiaohu pad self-test', 400, 400) -Property @{ WindowStyle = 0 }))
        $page = [Windows.Markup.XamlReader]::Parse('<StackPanel xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" Width="300" KeyboardNavigation.DirectionalNavigation="Cycle">
<UniformGrid Name="Cards" Columns="2" KeyboardNavigation.DirectionalNavigation="Contained"><RadioButton Name="One" Content="1"/><RadioButton Name="Two" Content="2"/></UniformGrid>
<CheckBox Name="Tick" Content="t"/><ComboBox Name="Drop"><ComboBoxItem Content="a" IsSelected="True"/><ComboBoxItem Content="b"/><ComboBoxItem Content="c"/></ComboBox>
<StackPanel Name="Ask"><Button Name="Yes" Content="y"/><Button Name="No" Content="n"/></StackPanel></StackPanel>')
        $source.RootVisual = $page
        $page.UpdateLayout()
        $el = @{}; foreach ($n in 'Cards', 'One', 'Two', 'Tick', 'Drop', 'Ask', 'Yes', 'No') { $el[$n] = $page.FindName($n) }
        $at = { [Windows.Input.Keyboard]::FocusedElement.Name }
        $settle = { $page.Dispatcher.Invoke([action] { }, [Windows.Threading.DispatcherPriority]::Background) }
        $clicks = New-Object System.Collections.ArrayList
        $el.No.Add_Click({ [void]$clicks.Add('No') })
        [void]$el.One.Focus()
        $way = foreach ($p in 'Right', 'Choose', 'Down', 'Choose', 'Down') { [void](Invoke-PadPress $p $page); & $at }
        & $check (($way -join ',') -eq 'Two,Two,Tick,Tick,Drop' -and $el.Two.IsChecked -and $el.Tick.IsChecked) "controller: moves between the cards, out of their grid, and chooses ($($way -join ','))"
        & $check ([string][Windows.Input.KeyboardNavigation]::GetDirectionalNavigation($el.Cards) -eq 'Contained') 'controller: the grid keeps the arrow keys as before'
        [void](Invoke-PadPress 'Choose' $page); & $settle
        $open = $el.Drop.IsDropDownOpen
        foreach ($p in 'Down', 'Down', 'Choose') { [void](Invoke-PadPress $p $page); & $settle }
        & $check ($open -and -not $el.Drop.IsDropDownOpen -and $el.Drop.SelectedIndex -eq 2) "controller: A opens a list, down and A pick from it (row $($el.Drop.SelectedIndex))"
        [void](Invoke-PadPress 'Choose' $page); & $settle
        $done = foreach ($p in 'Up', 'Back', 'Back') { Invoke-PadPress $p $page; & $settle }
        & $check (($done -join ',') -eq 'True,True,False' -and $el.Drop.SelectedIndex -eq 2) 'controller: B closes the list and changes nothing; the next B is the window''s'
        # A question over the page: the focus goes into it and stays there.
        [void](Invoke-PadPress 'Down' $el.Ask)
        $in = foreach ($p in 'Down', 'Down', 'Up', 'Up') { [void](Invoke-PadPress $p $el.Ask); & $at }
        & $check (@($in | Where-Object { $_ -notin 'Yes', 'No' }).Count -eq 0) "controller: a question keeps the focus ($($in -join ','))"
        [void]$el.No.Focus(); [void](Invoke-PadPress 'Choose' $el.Ask)
        & $check ($clicks.Count -eq 1) 'controller: A presses a button once'
    } finally { if ($source) { $source.Dispose() } }
}

function Invoke-SelfTestHeadless {
    $fails = New-Object System.Collections.Generic.List[string]
    $check = { param($cond, [string]$what) if ($cond) { Write-Host "ok: $what" } else { Write-Host "FAIL: $what"; $fails.Add($what) } }
    Write-Host "headless self-test under $(if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh' } else { 'Windows PowerShell' }) $($PSVersionTable.PSVersion)"
    $realStampsBefore = Get-RealSettingsWatchStamps $repo

    # 1. Script ASCII-only and PowerShell AST parse check.
    $nonAscii = [IO.File]::ReadAllBytes($PSCommandPath) | Where-Object { $_ -gt 127 } | Select-Object -First 1
    & $check ($null -eq $nonAscii) 'launcher-gui.ps1 is ASCII only'
    $tokens = $null; $parseErrors = $null
    $null = [System.Management.Automation.Language.Parser]::ParseFile($PSCommandPath, [ref]$tokens, [ref]$parseErrors)
    & $check ($parseErrors.Count -eq 0) "launcher-gui.ps1 parses cleanly via PowerShell AST ($($parseErrors.Count) errors)"

    # 2. Load JSON schema fixture (custom -SchemaFixture or built-in fixture).
    $fixtureJson = if ($SchemaFixture -and (Test-Path -LiteralPath $SchemaFixture -PathType Leaf)) {
        [IO.File]::ReadAllText($SchemaFixture, [Text.Encoding]::UTF8)
    } else {
        Get-SelfTestSchemaFixture
    }
    $schema = ConvertFrom-F1SchemaJson $fixtureJson
    & $check ($schema.version -eq 1 -and @($schema.pages).Count -eq 4 -and @($schema.settings).Count -ge 10) "schema fixture loaded ($((@($schema.pages)).Count) pages, $((@($schema.settings)).Count) settings)"

    # 3. Locale loading from locales\*.json (English + German + English fallback for unknown tag).
    $locEn = Read-LocaleCatalog $repo 'en'
    $locDe = Read-LocaleCatalog $repo 'de'
    $locFallback = Read-LocaleCatalog $repo 'xx-ZZ'
    & $check ($locEn.Tag -eq 'en' -and $locEn.Messages['setting.ray_tracing.label'] -eq 'Ray Tracing (HW DXR)' -and $locEn.Messages['menu.section.visual'] -eq 'VISUAL / UPSCALING') 'locales\en.json loaded with F1 menu label keys'
    & $check ($locDe.Tag -eq 'de' -and $locDe.Messages['setting.ray_tracing.label'] -eq 'Raytracing' -and $locDe.Messages['menu.section.visual'] -eq 'GRAFIK / UPSCALING' -and $locDe.Messages['look.start.display_mode.label'] -eq 'Fenstermodus') 'locales\de.json loaded with German F1 labels'
    & $check ($locFallback.Tag -eq 'en' -and $locFallback.Messages['setting.upscaler.label'] -eq 'Upscaler') 'unknown locale falls back cleanly to English'

    # 4. Missing victory.exe fallback: Get-F1SettingsSchema fails gracefully without throwing or opening a window.
    $missing = Get-F1SettingsSchema (Join-Path $repo 'nonexistent-victory-selftest.exe') $repo
    & $check ((-not $missing.Ok) -and $null -eq $missing.Schema -and $missing.Error -like '*victory.exe*') "missing victory.exe handled cleanly: $($missing.Error)"

    $tempRoot = if ($SelfTestTempRoot) { $SelfTestTempRoot } else { [IO.Path]::GetTempPath() }
    $tmp = Join-Path $tempRoot ('victory-launcher-selftest-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Force $tmp | Out-Null
    try {
        $sp = Join-Path $tmp $SettingsName

        # 5. Build model on empty file -> check pages, sections, order, kinds, defaults, restart flags.
        $emptyEntries = Read-SettingsFile $sp
        $model0 = New-F1SettingsModel $schema $emptyEntries $locEn @{}
        & $check ((@($model0.Pages | ForEach-Object { $_.Id }) -join ',') -eq 'xiaohu,controller,picture,untested') 'model builds all 4 F1 pages in exact order (xiaohu, controller, picture, untested)'

        # The Controller tab: its rows, their texts, and the lines they write and read back.
        $padPage = $model0.Pages | Where-Object { $_.Id -eq 'controller' } | Select-Object -First 1
        $padSecs = @($padPage.Sections | ForEach-Object { $_.Label }) -join ' | '
        & $check ($padPage.Label -eq 'Controller' -and $padSecs -like 'STICKS AND TRIGGERS | *PLAYSTATION CONTROLLER | BUTTONS') "the Controller tab has its sections ($padSecs)"
        $padKey = ($model0.ItemsById['bind_a'].Choices | Where-Object { $_.Id -eq 'key:space' } | Select-Object -First 1).Label
        $padBtn = ($model0.ItemsById['bind_a'].Choices | Where-Object { $_.Id -eq 'pad:b' } | Select-Object -First 1).Label
        & $check ($model0.ItemsById['bind_a'].Label -eq 'A / Cross' -and $padKey -ceq 'Key: Space' -and $padBtn -ceq 'B / Circle') "a button's row names buttons and keys ($padKey, $padBtn)"
        & $check ($model0.ItemsById['pad_left_sens'].CurrentId -eq '100' -and $model0.ItemsById['pad_left_curve'].CurrentId -eq 'linear' -and $model0.ItemsById['ds_light'].CurrentId -eq 'own' -and $model0.ItemsById['bind_a'].CurrentId -eq 'default') 'without a line every controller row is at its default'
        & $check ($model0.ManagedKeys.Contains('XIAOHU_PAD_BIND_A') -and $model0.ManagedKeys.Contains('XIAOHU_PAD_LEFT_SENS')) 'the lines of the controller rows count as the menu''s'
        $padSp = Join-Path (New-Item -ItemType Directory -Force (Join-Path $tmp 'controller-lines')).FullName 'victory-settings.txt'
        foreach ($case in @(@('pad_left_sens', '150', 'XIAOHU_PAD_LEFT_SENS=150'), @('pad_left_sens', '100', 'XIAOHU_PAD_LEFT_SENS='), @('pad_left_curve', 'quadratic', 'XIAOHU_PAD_LEFT_CURVE=quadratic'),
                @('ds_light', 'off', 'XIAOHU_DS_LIGHTBAR=off'), @('bind_a', 'pad:b', 'XIAOHU_PAD_BIND_A=pad:b'), @('bind_a', 'key:space', 'XIAOHU_PAD_BIND_A=key:space'), @('bind_a', 'default', 'XIAOHU_PAD_BIND_A='))) {
            [IO.File]::WriteAllText($padSp, "VICTORY_CUSTOM_KEEP=1`r`n", (New-Object Text.UTF8Encoding($false)))
            $padEntries = Read-SettingsFile $padSp
            Apply-F1SettingToEntries $model0.ItemsById[$case[0]].Spec $case[1] $padEntries $model0.Header
            Write-SettingsFile $padSp $padEntries
            $padLines = [IO.File]::ReadAllLines($padSp)
            $padBack = (New-F1SettingsModel $schema (Read-SettingsFile $padSp) $locEn @{}).ItemsById[$case[0]].CurrentId
            & $check (($padLines -contains $case[2]) -and ($padLines -contains 'VICTORY_CUSTOM_KEEP=1') -and $padBack -eq $case[1]) "$($case[0]) -> $($case[1]) writes '$($case[2])' and reads back ($padBack)"
        }
        $padDe = New-F1SettingsModel $schema $emptyEntries $locDe @{}
        & $check ($padDe.ItemsById['pad_left_sens'].Label -eq 'Linker Stick: Empfindlichkeit' -and ($padDe.ItemsById['bind_a'].Choices | Where-Object { $_.Id -eq 'key:space' }).Label -like '*Space*') 'the controller rows speak German'
        # Every language has every text of the tab.
        $padTexts = @($locEn.Messages.Keys | Where-Object { $_ -like 'setting.pad_*' -or $_ -like 'menu.section.pad_*' -or $_ -like 'pad_bind.*' -or $_ -in @('menu.page.controller', 'menu.page_about.controller', 'menu.section.playstation', 'setting.ps_input.about', 'setting.ds_light.about', 'setting.ds_trigger_strength.about', 'setting.xbox_triggers.about') })
        $padMissing = New-Object System.Collections.ArrayList
        foreach ($tag in $SupportedLocales) {
            $own = @{}
            $ownJson = [IO.File]::ReadAllText((Join-Path $repo "locales\$tag.json"), [Text.Encoding]::UTF8) | ConvertFrom-Json
            foreach ($prop in $ownJson.messages.PSObject.Properties) { $own[$prop.Name] = [string]$prop.Value }
            foreach ($k in $padTexts) { if (-not $own[$k]) { [void]$padMissing.Add("${tag}:$k") } }
        }
        & $check ($padTexts.Count -ge 60 -and $padMissing.Count -eq 0) "all $($SupportedLocales.Count) languages have the $($padTexts.Count) texts of the Controller tab$(if ($padMissing.Count) { ": missing $($padMissing -join ', ')" })"
        & $check (@($model0.Pages[0].Sections).Count -eq 4 -and $model0.Pages[0].Sections[0].Label -eq 'VISUAL / UPSCALING' -and $model0.Pages[0].Sections[3].Label -eq 'CONTROLS / INPUT') 'page 0 builds all 4 F1 sections with localized labels'
        & $check ($model0.ItemsById['ray_tracing'].Kind -eq 'toggle' -and $model0.ItemsById['ray_tracing'].CurrentId -eq 'off' -and $model0.ItemsById['ray_tracing'].RestartNeeded) 'ray_tracing: toggle, default off, restart_needed=true'
        & $check ($model0.ItemsById['fps_pill'].Kind -eq 'toggle' -and $model0.ItemsById['fps_pill'].CurrentId -eq 'on' -and (-not $model0.ItemsById['fps_pill'].RestartNeeded)) 'fps_pill: toggle, default on, restart_needed=false'
        & $check ($model0.ItemsById['reflex'].Kind -eq 'choice' -and $model0.ItemsById['antilag2'].Kind -eq 'toggle' -and $model0.ItemsById['antilag2'].CurrentId -eq 'off' -and (-not $model0.ItemsById['antilag2'].RestartNeeded) -and $model0.ItemsById['antilag2'].Label -eq 'Radeon Anti-Lag 2') 'antilag2: toggle beside reflex, default off, restart_needed=false, localized label'
        $modelIntel = New-F1SettingsModel $schema $entries0 $locEn @{} 'Intel(R) Arc(TM) B580 Graphics'
        $intelUpIds = @($modelIntel.ItemsById['upscaler'].Choices | ForEach-Object { $_.Id })
        $intelUpDefLabel = ($modelIntel.ItemsById['upscaler'].Choices | Where-Object { $_.Id -eq 'default' } | Select-Object -First 1).Label
        $intelFgIds = @($modelIntel.ItemsById['frame_generation'].Choices | ForEach-Object { $_.Id })
        $intelFgTypeIds = @($modelIntel.ItemsById['frame_generator'].Choices | ForEach-Object { $_.Id })
        $intelFgTypeDefLabel = ($modelIntel.ItemsById['frame_generator'].Choices | Where-Object { $_.Id -eq 'default' } | Select-Object -First 1).Label
        & $check ((-not $modelIntel.ItemsById.ContainsKey('reflex')) -and (-not $modelIntel.ItemsById.ContainsKey('antilag2')) -and (-not $modelIntel.ItemsById.ContainsKey('mfg_unlocker')) -and ($intelUpIds -notcontains 'dlss') -and ($intelUpIds -contains 'fsr') -and ($intelUpIds -contains 'xess') -and ($intelUpDefLabel -eq 'Default (XeSS / FSR)') -and ($intelFgTypeIds -notcontains 'dlss') -and ($intelFgTypeIds -contains 'fsr') -and ($intelFgTypeIds -contains 'mvfg') -and ($intelFgTypeDefLabel -eq 'Default (FSR)') -and ($intelFgIds -notcontains '4x') -and ($intelFgIds -contains '2x')) 'Intel Arc F1 model hides NVIDIA Reflex, DLSS upscaler/frame_generator, 4x FG, MFG unlocker, and AMD Anti-Lag 2 while keeping XeSS/FSR and 2x'
        # With XIAOHU_FG_SAVED_X a 3x or 4x saved in F1 is shown as what it is on every card, not as the choice the row happened to stand at.
        $fgSavedSp = Join-Path (New-Item -ItemType Directory -Force (Join-Path $tmp 'saved-4x')).FullName 'victory-settings.txt'
        $fgSavedEntries = Read-SettingsFile $fgSavedSp
        Apply-F1SettingToEntries $model0.ItemsById['frame_generation'].Spec '4x' $fgSavedEntries $model0.Header
        [void](Set-SettingEntry $fgSavedEntries 'XIAOHU_FG_SAVED_X' '1')
        $fgSavedBad = @(foreach ($gpu in @('Intel(R) Arc(TM) B580 Graphics', 'AMD Radeon RX 7800 XT', 'NVIDIA GeForce GTX 1660 Ti', 'NVIDIA GeForce RTX 4070')) {
                $row = (New-F1SettingsModel $schema $fgSavedEntries $locEn @{} $gpu).ItemsById['frame_generation']
                if ($row.CurrentId -ne '4x' -or @($row.Choices | ForEach-Object { $_.Id }) -notcontains $row.CurrentId) { $gpu }
            })
        & $check ($fgSavedBad.Count -eq 0) "a saved 4x is among the choices of every card ($($fgSavedBad -join ', '))"
        $modelAmd = New-F1SettingsModel $schema $entries0 $locEn @{} 'AMD Radeon RX 7800 XT'
        $amdUpIds = @($modelAmd.ItemsById['upscaler'].Choices | ForEach-Object { $_.Id })
        $amdUpDefLabel = ($modelAmd.ItemsById['upscaler'].Choices | Where-Object { $_.Id -eq 'default' } | Select-Object -First 1).Label
        $amdFgTypeIds = @($modelAmd.ItemsById['frame_generator'].Choices | ForEach-Object { $_.Id })
        $amdHid = @('reflex', 'dlss_preset', 'mfg_unlocker' | Where-Object { $modelAmd.ItemsById.ContainsKey($_) }).Count -eq 0
        & $check ($amdHid -and $modelAmd.ItemsById.ContainsKey('antilag2') -and ($amdUpIds -notcontains 'dlss') -and ($amdUpIds -contains 'fsr') -and ($amdUpDefLabel -eq 'Default (FSR)') -and ($amdFgTypeIds -notcontains 'dlss') -and ($amdFgTypeIds -contains 'fsr') -and ($amdFgTypeIds -contains 'mvfg')) 'AMD F1 model hides NVIDIA Reflex, DLSS and the MFG unlocker, and keeps Radeon Anti-Lag 2'
        $modelGtx = New-F1SettingsModel $schema $entries0 $locEn @{} 'NVIDIA GeForce GTX 1660 Ti'
        $gtxUpIds = @($modelGtx.ItemsById['upscaler'].Choices | ForEach-Object { $_.Id })
        $gtxFgIds = @($modelGtx.ItemsById['frame_generator'].Choices | ForEach-Object { $_.Id })
        $gtxUpDefLabel = ($modelGtx.ItemsById['upscaler'].Choices | Where-Object { $_.Id -eq 'default' } | Select-Object -First 1).Label
        $gtxShown = @('dlss_preset', 'mfg_unlocker', 'ray_tracing', 'steady_shadows', 'reflection_rays' | Where-Object { $modelGtx.ItemsById.ContainsKey($_) })
        & $check ($gtxShown.Count -eq 0 -and $modelGtx.ItemsById.ContainsKey('reflex') -and $modelGtx.ItemsById.ContainsKey('frame_generation') -and ($gtxUpIds -notcontains 'dlss') -and ($gtxUpIds -contains 'fsr') -and ($gtxUpIds -contains 'xess') -and ($gtxUpDefLabel -eq 'Default (FSR)') -and ($gtxFgIds -notcontains 'dlss') -and ($gtxFgIds -contains 'fsr') -and ($gtxFgIds -contains 'mvfg')) "GTX 16 F1 model hides DLSS, the MFG unlocker and ray tracing, and keeps Reflex, FSR, XeSS and frame generation ($($gtxShown -join ', '))"
        $modelRtx20 = New-F1SettingsModel $schema $entries0 $locEn @{} 'NVIDIA GeForce RTX 2060'
        & $check ($modelRtx20.AllItems.Count -eq $model0.AllItems.Count -and $modelGtx.AllItems.Count -lt $model0.AllItems.Count -and @($modelRtx20.ItemsById['upscaler'].Choices).Count -eq @($model0.ItemsById['upscaler'].Choices).Count) 'an RTX 20 card keeps every row and choice'
        & $check ((Test-Gtx16Fsr 'NVIDIA GeForce GTX 1650' @{} @{}) -and (Test-Gtx16Fsr 'NVIDIA GeForce GTX 1660 SUPER' $null $null) -and
            (-not (Test-Gtx16Fsr 'NVIDIA GeForce GTX 1650' @{ XIAOHU_GTX16_FSR = '0' } $null)) -and (-not (Test-Gtx16Fsr 'NVIDIA GeForce GTX 1650' $null @{ VICTORY_GTX16_FSR = 'off' })) -and
            (-not (Test-Gtx16Fsr 'NVIDIA GeForce RTX 2060' $null $null)) -and (-not (Test-Gtx16Fsr 'NVIDIA GeForce GTX 1080' $null $null)) -and (-not (Test-Gtx16Fsr 'AMD Radeon RX 6600' $null $null))) 'a GTX 16 starts with FSR as other cards do, unless XIAOHU_GTX16_FSR=0; no other card does'
        & $check ((Resolve-LocaleTag 'it') -eq 'it' -and (Resolve-LocaleTag 'it-IT') -eq 'it') 'Resolve-LocaleTag supports Italian (it)'
        & $check ((Format-TitleCaseChoice 'xess') -ceq 'XeSS' -and (Format-TitleCaseChoice 'dlaa') -ceq 'DLAA' -and (Format-TitleCaseChoice 'native') -ceq 'Native / DLAA') 'Format-TitleCaseChoice matches Rust casing for xess, dlaa, and native'
        $fgSecIds = @($model0.Pages[0].Sections[1].Items | ForEach-Object { $_.Id })
        $fgPos = [Array]::IndexOf($fgSecIds, 'frame_generation')
        & $check ($fgPos -ge 0 -and $fgSecIds[$fgPos + 1] -eq 'mfg_unlocker' -and $model0.ItemsById['mfg_unlocker'].Kind -eq 'toggle' -and $model0.ItemsById['mfg_unlocker'].CurrentId -eq 'off' -and $model0.ItemsById['mfg_unlocker'].RestartNeeded -and $model0.ItemsById['mfg_unlocker'].Label -eq 'MFG Unlocker: DLSS frame generation on RTX 20/30, 3x/4x on RTX 40 (beta)') 'mfg_unlocker: next to frame_generation in framegen, toggle, default off, restart_needed=true, localized label'
        $modelRtx40 = New-F1SettingsModel $schema $emptyEntries $locEn @{} 'NVIDIA GeForce RTX 4070'
        $rtx40FgIds = @($modelRtx40.ItemsById['frame_generation'].Choices | ForEach-Object { $_.Id })
        & $check ($modelRtx40.ItemsById.ContainsKey('mfg_unlocker') -and ($rtx40FgIds -contains '3x') -and ($rtx40FgIds -contains '4x')) 'RTX 40 F1 model exposes mfg_unlocker and 3x/4x frame_generation choices'
        $rtx40Gen = $modelRtx40.ItemsById['frame_generator']
        & $check ((@($rtx40Gen.Choices | ForEach-Object { $_.Id }) -contains 'mvfg') -and -not $rtx40Gen.RestartNeeded -and $rtx40Gen.About.Contains('MVFG is lighter on the card than DLSS') -and $modelRtx40.ItemsById.ContainsKey('fg_by_load')) 'RTX 40 F1 model offers MVFG, says it is lighter and may look different, and has 2x or 3x by load'
        $winLabels = @($model0.ItemsById['display_mode'].Choices | ForEach-Object { $_.Label }) -join ' | '
        & $check ($model0.ItemsById['display_mode'].Label -eq 'Window mode' -and $winLabels -ceq 'Automatic (full picture) | Window | Full screen') "display_mode uses locales\en.json labels ($winLabels)"
        # Window mode: no line = nobody has chosen; the empty line of older versions = a window gone back to; each choice has its word.
        & $check ($model0.ItemsById['display_mode'].CurrentId -eq 'automatic') 'display_mode without a line reads as automatic'
        $winDir = Join-Path $tmp 'window-mode'
        New-Item -ItemType Directory -Force $winDir | Out-Null
        $winSp = Join-Path $winDir $SettingsName
        foreach ($case in @(@('XIAOHU_DISPLAY_MODE=', 'windowed'), @('VICTORY_DISPLAY_MODE=', 'windowed'), @('XIAOHU_DISPLAY_MODE=windowed', 'windowed'),
                @('XIAOHU_DISPLAY_MODE=automatic', 'automatic'), @('XIAOHU_DISPLAY_MODE=borderless', 'borderless'), @('XIAOHU_VSYNC=', 'automatic'))) {
            [IO.File]::WriteAllText($winSp, "$($case[0])`r`n", (New-Object Text.UTF8Encoding($false)))
            $winGot = (New-F1SettingsModel $schema (Read-SettingsFile $winSp) $locEn @{}).ItemsById['display_mode'].CurrentId
            & $check ($winGot -eq $case[1]) "a settings file with '$($case[0])' shows display_mode=$($case[1]) (got $winGot)"
        }
        foreach ($winPick in @('windowed', 'automatic', 'borderless')) {
            [IO.File]::WriteAllText($winSp, "VICTORY_DISPLAY_MODE=borderless`r`nXIAOHU_DISPLAY_MODE=`r`n", (New-Object Text.UTF8Encoding($false)))
            $winEntries = Read-SettingsFile $winSp
            Apply-F1SettingToEntries $model0.ItemsById['display_mode'].Spec $winPick $winEntries $model0.Header
            Write-SettingsFile $winSp $winEntries
            $winLines = @([IO.File]::ReadAllLines($winSp))
            $winBack = (New-F1SettingsModel $schema (Read-SettingsFile $winSp) $locEn @{}).ItemsById['display_mode'].CurrentId
            & $check (($winLines -ccontains "XIAOHU_DISPLAY_MODE=$winPick") -and ($winLines -ccontains 'VICTORY_DISPLAY_MODE=') -and $winBack -eq $winPick) "display_mode=$winPick is written by its word, over the other name, and reads back"
        }
        & $check ($model0.ItemsById['vsync'].Kind -eq 'toggle' -and $model0.ItemsById['vsync'].CurrentId -eq 'off' -and $model0.ItemsById['vsync'].RestartNeeded -and $model0.ItemsById['vsync'].Label -eq 'V-Sync (no tearing)') 'vsync: toggle, default off, restart_needed=true, localized label V-Sync (no tearing)'
        & $check ($model0.ItemsById['skip_intro'].Kind -eq 'choice' -and $model0.ItemsById['skip_intro'].CurrentId -eq 'auto' -and $model0.ItemsById['skip_intro'].RestartNeeded -and $model0.ItemsById['skip_intro'].Label -eq 'Skip intro movie') 'skip_intro: choice, default auto, restart_needed=true, localized label Skip intro movie'
        & $check ($model0.ItemsById['load_tip'].Kind -eq 'choice' -and $model0.ItemsById['load_tip'].CurrentId -eq 'short' -and $model0.ItemsById['load_tip'].RestartNeeded -and $model0.ItemsById['load_tip'].Label -eq 'Loading scene') 'load_tip: choice, default short, restart_needed=true, localized label Loading scene'

        # Verify German model mirrors German locale keys.
        $modelDe = New-F1SettingsModel $schema $emptyEntries $locDe @{}
        & $check ($modelDe.Pages[0].Sections[0].Label -eq 'GRAFIK / UPSCALING' -and $modelDe.ItemsById['display_mode'].Label -eq 'Fenstermodus' -and $modelDe.ItemsById['display_mode'].Choices[0].Label -eq 'Automatisch (volles Bild)' -and $modelDe.ItemsById['display_mode'].Choices[2].Label -eq 'Vollbild') 'German model mirrors locales\de.json section and choice labels'

        # 6. Round-trip victory-settings.txt preserving two foreign lines + a user comment, collapsing duplicates.
        $seed = @(
            $DefaultSettingsHeader,
            '# Keep my benchmark note',
            'VICTORY_HW_RT=0',
            'VICTORY_CUSTOM_TEST=42',
            'VICTORY_HW_RT=0',
            'XIAOHU_PIPELINE_WAIT_MS=8',
            'FOREIGN_RAW_FLAG=hello'
        ) -join "`r`n"
        [IO.File]::WriteAllText($sp, ($seed + "`r`n"), (New-Object Text.UTF8Encoding($false)))
        $entries = Read-SettingsFile $sp
        Apply-F1SettingToEntries $model0.ItemsById['ray_tracing'].Spec 'on' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['upscaler'].Spec 'fsr' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['upscaler_mode'].Spec 'ultra performance' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['resolution'].Spec '2560x1440' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['frame_generation'].Spec '4x' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['mfg_unlocker'].Spec 'on' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['reflex'].Spec 'boost' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['antilag2'].Spec 'on' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['frame_rate'].Spec 'uncapped' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['display_mode'].Spec 'borderless' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['vsync'].Spec 'on' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['language'].Spec 'de' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['mnk_mode'].Spec 'foxhound' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['mnk_preset'].Spec 'modern' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['gamma'].Spec '18' $entries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['water_quality'].Spec 'low' $entries $model0.Header
        Write-SettingsFile $sp $entries

        $bytes = [IO.File]::ReadAllBytes($sp)
        $rawOut = [Text.Encoding]::UTF8.GetString($bytes)
        $outLines = @($rawOut -split "`r`n")
        & $check (-not ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF)) 'written without UTF-8 BOM'
        & $check (($rawOut -replace "`r`n", '') -notmatch "[`r`n]" -and $rawOut.EndsWith("`r`n")) 'written with CRLF line ends only'
        & $check ($outLines -ccontains '# Keep my benchmark note') 'user comment preserved in place'
        & $check ($outLines -ccontains 'VICTORY_CUSTOM_TEST=42' -and $outLines -ccontains 'XIAOHU_PIPELINE_WAIT_MS=8' -and $outLines -ccontains 'FOREIGN_RAW_FLAG=hello') 'foreign lines (VICTORY_*, XIAOHU_*, raw) preserved in place'
        & $check (@($outLines | Where-Object { $_ -match '^VICTORY_HW_RT=' }).Count -eq 1 -and ($outLines -ccontains 'VICTORY_HW_RT=1')) 'managed key VICTORY_HW_RT written once with updated value'
        & $check (($outLines -ccontains 'VICTORY_UPSCALER=fsr') -and ($outLines -ccontains 'VICTORY_PC_FSR=1')) 'multi-key upscaler=fsr writes both VICTORY_UPSCALER and VICTORY_PC_FSR'
        & $check (($outLines -ccontains 'VICTORY_MENU_RES=1440') -and ($outLines -ccontains 'VICTORY_RESOLUTION=2560x1440')) 'multi-key resolution=2560x1440 writes both VICTORY_MENU_RES and VICTORY_RESOLUTION'
        & $check (($outLines -ccontains 'VICTORY_MENU_FPS=1000') -and ($outLines -ccontains 'VICTORY_FRAME_INTERVAL_MS=0')) 'multi-key frame_rate=uncapped writes both VICTORY_MENU_FPS and VICTORY_FRAME_INTERVAL_MS'
        & $check ($outLines -ccontains 'XIAOHU_DISPLAY_MODE=borderless') 'XIAOHU_DISPLAY_MODE written and preserved'
        & $check (($outLines -ccontains 'VICTORY_REFLEX=boost') -and ($outLines -ccontains 'VICTORY_ANTILAG2=1')) 'reflex=boost and antilag2=on write VICTORY_REFLEX=boost and VICTORY_ANTILAG2=1'
        & $check ($outLines -ccontains 'XIAOHU_VSYNC=1') 'XIAOHU_VSYNC=1 written for vsync=on'
        & $check ($outLines -ccontains 'XIAOHU_MFG_UNLOCKER=1') 'XIAOHU_MFG_UNLOCKER=1 written for mfg_unlocker=on'

        # Re-read and rebuild model to confirm lossless round-trip.
        $reEntries = Read-SettingsFile $sp
        $model1 = New-F1SettingsModel $schema $reEntries $locEn @{}
        & $check ($model1.ItemsById['ray_tracing'].CurrentId -eq 'on' -and $model1.ItemsById['upscaler'].CurrentId -eq 'fsr' -and $model1.ItemsById['upscaler_mode'].CurrentId -eq 'ultra performance') 'round-trip read: ray_tracing, upscaler, upscaler_mode match'
        & $check ($model1.ItemsById['resolution'].CurrentId -eq '2560x1440' -and $model1.ItemsById['frame_generation'].CurrentId -eq '4x' -and $model1.ItemsById['mfg_unlocker'].CurrentId -eq 'on' -and $model1.ItemsById['reflex'].CurrentId -eq 'boost' -and $model1.ItemsById['antilag2'].CurrentId -eq 'on' -and $model1.ItemsById['frame_rate'].CurrentId -eq 'uncapped') 'round-trip read: resolution, frame_generation, mfg_unlocker, reflex, antilag2, frame_rate match'
        & $check ($model1.ItemsById['display_mode'].CurrentId -eq 'borderless' -and $model1.ItemsById['vsync'].CurrentId -eq 'on' -and $model1.ItemsById['language'].CurrentId -eq 'de' -and $model1.ItemsById['mnk_mode'].CurrentId -eq 'foxhound' -and $model1.ItemsById['mnk_preset'].CurrentId -eq 'modern') 'round-trip read: display_mode, vsync, language, mnk_mode, mnk_preset match'
        & $check ($outLines -ccontains 'XIAOHU_MNK_PRESET=modern') 'mnk_preset=modern writes XIAOHU_MNK_PRESET=modern (an explicit Modern PC choice sticks)'
        & $check ($model0.ItemsById['mnk_preset'].CurrentId -eq 'suggested') 'mnk_preset defaults to suggested when unset'
        foreach ($legacyPreset in @('default', 'suggested')) {
            $spPreset = Join-Path $tmp "legacy-mnk-preset-$legacyPreset.txt"
            [IO.File]::WriteAllText($spPreset, "XIAOHU_MNK_PRESET=$legacyPreset`r`n", (New-Object Text.UTF8Encoding($false)))
            $mPreset = New-F1SettingsModel $schema (Read-SettingsFile $spPreset) $locEn @{}
            & $check ($mPreset.ItemsById['mnk_preset'].CurrentId -eq 'suggested') "XIAOHU_MNK_PRESET=$legacyPreset reads as suggested (default)"
        }
        & $check ($model1.ItemsById['gamma'].CurrentId -eq '18' -and $model1.ItemsById['water_quality'].CurrentId -eq 'low') 'round-trip read: Picture (gamma) and Untested (water_quality) match'

        # Verify mfg_unlocker=off round-trip and hand-added VICTORY_MFG_UNLOCKER=1 alias detection.
        Apply-F1SettingToEntries $model1.ItemsById['mfg_unlocker'].Spec 'off' $reEntries $model1.Header
        Write-SettingsFile $sp $reEntries
        $mMfgOff = New-F1SettingsModel $schema (Read-SettingsFile $sp) $locEn @{}
        & $check ($mMfgOff.ItemsById['mfg_unlocker'].CurrentId -eq 'off') 'mfg_unlocker=off round-trips via XIAOHU_MFG_UNLOCKER=0'
        $spLegacyMfg = Join-Path $tmp 'legacy-mfg.txt'
        [IO.File]::WriteAllText($spLegacyMfg, "VICTORY_MFG_UNLOCKER=1`r`n", (New-Object Text.UTF8Encoding($false)))
        $mLegacyMfg = New-F1SettingsModel $schema (Read-SettingsFile $spLegacyMfg) $locEn @{}
        & $check ($mLegacyMfg.ItemsById['mfg_unlocker'].CurrentId -eq 'on') 'hand-added VICTORY_MFG_UNLOCKER=1 reflects as mfg_unlocker=on when XIAOHU_MFG_UNLOCKER is unset'

        # Verify skip_intro round-trip (on/off/auto) and legacy 1/0 + VICTORY_SKIP_INTRO aliases.
        $introDir = Join-Path $tmp 'skip-intro'
        New-Item -ItemType Directory -Force -Path $introDir | Out-Null
        $spIntro = Join-Path $introDir $SettingsName
        [IO.File]::WriteAllText($spIntro, "VICTORY_SKIP_INTRO=1`r`n", (New-Object Text.UTF8Encoding($false)))
        $mIntroLegacy = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
        & $check ($mIntroLegacy.ItemsById['skip_intro'].CurrentId -eq 'on') 'legacy VICTORY_SKIP_INTRO=1 reads as skip_intro=on'
        $introEntries = Read-SettingsFile $spIntro
        Apply-F1SettingToEntries $mIntroLegacy.ItemsById['skip_intro'].Spec 'off' $introEntries $mIntroLegacy.Header
        Write-SettingsFile $spIntro $introEntries
        $introLines = @(([IO.File]::ReadAllText($spIntro)) -split "`r`n")
        $mIntroOff = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
        & $check (($introLines -ccontains 'XIAOHU_SKIP_INTRO=off') -and ($introLines -ccontains 'VICTORY_SKIP_INTRO=') -and $mIntroOff.ItemsById['skip_intro'].CurrentId -eq 'off') 'skip_intro=off writes XIAOHU_SKIP_INTRO=off and clears stale VICTORY_SKIP_INTRO'
        Apply-F1SettingToEntries $mIntroOff.ItemsById['skip_intro'].Spec 'auto' $introEntries $mIntroOff.Header
        Write-SettingsFile $spIntro $introEntries
        $mIntroAuto = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
        & $check ($mIntroAuto.ItemsById['skip_intro'].CurrentId -eq 'auto') 'skip_intro=auto round-trips via empty XIAOHU_SKIP_INTRO='
        [IO.File]::WriteAllText($spIntro, "XIAOHU_SKIP_INTRO=0`r`n", (New-Object Text.UTF8Encoding($false)))
        $mIntroZero = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
        & $check ($mIntroZero.ItemsById['skip_intro'].CurrentId -eq 'off') 'legacy XIAOHU_SKIP_INTRO=0 reads as skip_intro=off'

        # Verify load_tip round-trip: keep is written, short (the default) leaves the variable empty.
        [IO.File]::WriteAllText($spIntro, "", (New-Object Text.UTF8Encoding($false)))
        $tipEntries = Read-SettingsFile $spIntro
        $mTip = New-F1SettingsModel $schema $tipEntries $locEn @{}
        Apply-F1SettingToEntries $mTip.ItemsById['load_tip'].Spec 'keep' $tipEntries $mTip.Header
        Write-SettingsFile $spIntro $tipEntries
        $mTipKeep = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
        & $check ((@(([IO.File]::ReadAllText($spIntro)) -split "`r`n") -ccontains 'XIAOHU_LOAD_TIP=keep') -and $mTipKeep.ItemsById['load_tip'].CurrentId -eq 'keep') 'load_tip=keep writes XIAOHU_LOAD_TIP=keep and reads back'
        Apply-F1SettingToEntries $mTipKeep.ItemsById['load_tip'].Spec 'short' $tipEntries $mTipKeep.Header
        Write-SettingsFile $spIntro $tipEntries
        $mTipShort = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
        & $check ($mTipShort.ItemsById['load_tip'].CurrentId -eq 'short') 'load_tip=short round-trips via empty XIAOHU_LOAD_TIP='

        # The rows for switches: their defaults, on and off, a value typed by hand, and what the row says of a restart.
        foreach ($sw in @(
                @('steady_shadows', 'XIAOHU_GI_FRESH', 'VICTORY_GI_FRESH', 'off', 'on', $false, 'Steadier shadows on moving things'),
                @('reflection_rays', 'XIAOHU_REFL_RAYS_HIGH', 'VICTORY_REFL_RAYS_HIGH', 'normal', 'more', $true, 'Reflection rays'),
                @('room_light', 'XIAOHU_AMBIENT_ROOM_NEAR', 'VICTORY_AMBIENT_ROOM_NEAR', 'off', 'on', $true, 'Room light (experimental)'),
                @('even_frames', 'XIAOHU_FG_EVEN_SHOW', 'VICTORY_FG_EVEN_SHOW', 'off', 'on', $false, 'Even frames', 'on'),
                @('fg_by_load', 'XIAOHU_FG_AUTO', 'VICTORY_FG_AUTO', 'off', 'on', $false, '2x or 3x by load'),
                @('adaptive_frame', 'XIAOHU_BRAIN', 'VICTORY_BRAIN', 'off', 'on', $false, 'Quicker controls (experimental)'),
                @('neural_forecast', 'XIAOHU_BRAIN_NEURAL', 'VICTORY_BRAIN_NEURAL', 'off', 'on', $false, 'Neural forecast (experimental)'),
                @('skip_hidden', 'XIAOHU_SKIP_HIDDEN', 'VICTORY_SKIP_HIDDEN', 'off', 'on', $false, 'Skip what you can''t see (experimental)'),
                @('tune_pc', 'XIAOHU_TUNE', 'VICTORY_TUNE', 'off', 'on', $false, 'Tune for this PC (experimental)'),
                @('steady_fps', 'XIAOHU_LOAD_GOVERNOR', 'VICTORY_LOAD_GOVERNOR', 'off', 'on', $true, 'Steady frame rate'),
                @('fast_detail', 'XIAOHU_FAST_DETAIL', 'VICTORY_FAST_DETAIL', 'off', 'on', $false, 'Less detail while driving fast'),
                @('road_ahead', 'XIAOHU_ROAD_AHEAD', 'VICTORY_ROAD_AHEAD', 'off', 'on', $true, 'Load ahead while driving'),
                @('console_pace', 'XIAOHU_CONSOLE_PACE', 'VICTORY_CONSOLE_PACE', 'off', 'on', $true, 'Console pace for hidden work'))) {
            $swId, $swVar, $swAlias, $swOff, $swOn, $swRestart, $swLabel, $swStart = $sw
            if (-not $swStart) { $swStart = $swOff }
            [IO.File]::WriteAllText($spIntro, "", (New-Object Text.UTF8Encoding($false)))
            $swEntries = Read-SettingsFile $spIntro
            $mSw = New-F1SettingsModel $schema $swEntries $locEn @{}
            $swItem = $mSw.ItemsById[$swId]
            & $check ($swItem.CurrentId -eq $swStart -and $swItem.RestartNeeded -eq $swRestart -and $swItem.Label -eq $swLabel) "${swId}: default $swStart, restart_needed=$swRestart, label $swLabel"
            Apply-F1SettingToEntries $swItem.Spec $swOn $swEntries $mSw.Header
            Write-SettingsFile $spIntro $swEntries
            $mSwOn = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
            & $check ((@(([IO.File]::ReadAllText($spIntro)) -split "`r`n") -ccontains "$swVar=1") -and $mSwOn.ItemsById[$swId].CurrentId -eq $swOn) "$swId=$swOn writes $swVar=1 and reads back"
            Apply-F1SettingToEntries $mSwOn.ItemsById[$swId].Spec $swOff $swEntries $mSwOn.Header
            Write-SettingsFile $spIntro $swEntries
            $mSwOff = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
            & $check ((@(([IO.File]::ReadAllText($spIntro)) -split "`r`n") -ccontains "$swVar=0") -and $mSwOff.ItemsById[$swId].CurrentId -eq $swOff) "$swId=$swOff writes $swVar=0 and reads back"
            [IO.File]::WriteAllText($spIntro, "$swAlias=true`r`n", (New-Object Text.UTF8Encoding($false)))
            $mSwHand = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
            & $check ($mSwHand.ItemsById[$swId].CurrentId -eq $swOn) "$swAlias=true typed by hand shows as $swOn"
            foreach ($swTag in @('de', 'es', 'fr', 'it', 'pl', 'pt-BR', 'ru', 'tr', 'zh-CN', 'zh-TW')) {
                $swMsgs = (Read-LocaleCatalog $repo $swTag).Messages
                & $check ($swMsgs["setting.$swId.about"] -and $swMsgs["setting.$swId.about"] -cne $locEn.Messages["setting.$swId.about"]) "$swId is translated ($swTag)"
            }
        }
        # Graphics preset: Low writes the preset's key, Series S (the default) the empty line; a key typed by hand is read.
        [IO.File]::WriteAllText($spIntro, "", (New-Object Text.UTF8Encoding($false)))
        $gpEntries = Read-SettingsFile $spIntro
        $mGp = New-F1SettingsModel $schema $gpEntries $locEn @{}
        $gpItem = $mGp.ItemsById['graphics_preset']
        $gpLabels = @($gpItem.Choices | ForEach-Object { $_.Label }) -join ' | '
        & $check ($gpItem.CurrentId -eq 'series_s' -and $gpItem.RestartNeeded -and $gpItem.Label -eq 'Graphics preset' -and $gpLabels -ceq 'Series S | Low') "graphics_preset: default series_s, restart_needed=true, choices $gpLabels"
        Apply-F1SettingToEntries $gpItem.Spec 'low' $gpEntries $mGp.Header
        Write-SettingsFile $spIntro $gpEntries
        $mGpLow = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
        & $check ((@(([IO.File]::ReadAllText($spIntro)) -split "`r`n") -ccontains 'XIAOHU_PRESET_KEY=0x7c3f7b63') -and $mGpLow.ItemsById['graphics_preset'].CurrentId -eq 'low') 'graphics_preset=low writes XIAOHU_PRESET_KEY=0x7c3f7b63 and reads back'
        Apply-F1SettingToEntries $mGpLow.ItemsById['graphics_preset'].Spec 'series_s' $gpEntries $mGpLow.Header
        Write-SettingsFile $spIntro $gpEntries
        $mGpOwn = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
        & $check ((@(([IO.File]::ReadAllText($spIntro)) -split "`r`n") -ccontains 'XIAOHU_PRESET_KEY=') -and $mGpOwn.ItemsById['graphics_preset'].CurrentId -eq 'series_s') 'graphics_preset=series_s round-trips via empty XIAOHU_PRESET_KEY='
        [IO.File]::WriteAllText($spIntro, "VICTORY_PRESET_KEY=7c3f7b63`r`n", (New-Object Text.UTF8Encoding($false)))
        $mGpHand = New-F1SettingsModel $schema (Read-SettingsFile $spIntro) $locEn @{}
        & $check ($mGpHand.ItemsById['graphics_preset'].CurrentId -eq 'low') 'VICTORY_PRESET_KEY=7c3f7b63 typed by hand shows as low'
        foreach ($gpTag in @('de', 'es', 'fr', 'it', 'pl', 'pt-BR', 'ru', 'tr', 'zh-CN', 'zh-TW')) {
            $gpMsgs = (Read-LocaleCatalog $repo $gpTag).Messages
            & $check ($gpMsgs['setting.graphics_preset.about'] -and $gpMsgs['setting.graphics_preset.about'] -cne $locEn.Messages['setting.graphics_preset.about'] -and $gpMsgs['setting.frame_generator.about'].Contains('RTX 4070')) "graphics_preset and the MVFG sentence are translated ($gpTag)"
        }
        # A setting without a row any more: its saved line stays in the file through another change.
        [IO.File]::WriteAllText($spIntro, "XIAOHU_SETTING_GRASS_LOD=2`r`n", (New-Object Text.UTF8Encoding($false)))
        $goneEntries = Read-SettingsFile $spIntro
        $mGone = New-F1SettingsModel $schema $goneEntries $locEn @{}
        Apply-F1SettingToEntries $mGone.ItemsById['even_frames'].Spec 'on' $goneEntries $mGone.Header
        Write-SettingsFile $spIntro $goneEntries
        $goneLines = @(([IO.File]::ReadAllText($spIntro)) -split "`r`n")
        & $check (-not $mGone.ItemsById.ContainsKey('grass_lod') -and $goneLines -ccontains 'XIAOHU_SETTING_GRASS_LOD=2' -and $goneLines -ccontains 'XIAOHU_FG_EVEN_SHOW=1') 'the saved line of a setting without a row stays in the file'

        # HDR rows: default off / auto / default paper white; on, 1000 nits, 200 nits round-trip; Auto and the
        # default write nothing; a hand-typed 150 reads as the default; an older VICTORY_HDR=1 reads as on.
        $dispIds = @($model0.Pages[0].Sections[2].Items | ForEach-Object { $_.Id })
        $vsPos = [Array]::IndexOf($dispIds, 'vsync')
        & $check ($vsPos -ge 0 -and $dispIds[$vsPos + 1] -eq 'hdr' -and $dispIds[$vsPos + 2] -eq 'hdr_peak' -and $dispIds[$vsPos + 3] -eq 'hdr_paper_white') 'hdr, hdr_peak, hdr_paper_white follow vsync in the display section'
        & $check ($model0.ItemsById['hdr'].Kind -eq 'toggle' -and $model0.ItemsById['hdr'].CurrentId -eq 'off' -and $model0.ItemsById['hdr'].RestartNeeded -and $model0.ItemsById['hdr'].Label -eq 'HDR') 'hdr: toggle, default off, restart_needed=true, label HDR'
        & $check ($model0.ItemsById['hdr_peak'].CurrentId -eq 'auto' -and $model0.ItemsById['hdr_paper_white'].CurrentId -eq 'default' -and $model0.ItemsById['hdr_peak'].Label -eq 'HDR Peak Brightness' -and $model0.ItemsById['hdr_paper_white'].Label -eq 'HDR UI Brightness') 'hdr_peak default auto, hdr_paper_white default, localized labels'
        $hdrDir = Join-Path $tmp 'hdr'
        New-Item -ItemType Directory -Force -Path $hdrDir | Out-Null
        $spHdr = Join-Path $hdrDir $SettingsName
        [IO.File]::WriteAllText($spHdr, "VICTORY_CUSTOM_TEST=42`r`n", (New-Object Text.UTF8Encoding($false)))
        $hdrEntries = Read-SettingsFile $spHdr
        Apply-F1SettingToEntries $model0.ItemsById['hdr'].Spec 'on' $hdrEntries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['hdr_peak'].Spec '1000' $hdrEntries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['hdr_paper_white'].Spec '200' $hdrEntries $model0.Header
        Write-SettingsFile $spHdr $hdrEntries
        $hdrLines = @(([IO.File]::ReadAllText($spHdr)) -split "`r`n")
        & $check (($hdrLines -ccontains 'XIAOHU_HDR=1') -and ($hdrLines -ccontains 'XIAOHU_HDR_MAX_NITS=1000') -and ($hdrLines -ccontains 'XIAOHU_HDR_PAPER_WHITE=200') -and ($hdrLines -ccontains 'VICTORY_CUSTOM_TEST=42')) 'hdr=on, 1000 nits, 200 nits written as XIAOHU_HDR / _MAX_NITS / _PAPER_WHITE'
        $mHdr = New-F1SettingsModel $schema (Read-SettingsFile $spHdr) $locEn @{}
        & $check ($mHdr.ItemsById['hdr'].CurrentId -eq 'on' -and $mHdr.ItemsById['hdr_peak'].CurrentId -eq '1000' -and $mHdr.ItemsById['hdr_paper_white'].CurrentId -eq '200') 'round-trip read: hdr, hdr_peak, hdr_paper_white match'
        $hdrEntries = Read-SettingsFile $spHdr
        Apply-F1SettingToEntries $mHdr.ItemsById['hdr'].Spec 'off' $hdrEntries $mHdr.Header
        Apply-F1SettingToEntries $mHdr.ItemsById['hdr_peak'].Spec 'auto' $hdrEntries $mHdr.Header
        Apply-F1SettingToEntries $mHdr.ItemsById['hdr_paper_white'].Spec 'default' $hdrEntries $mHdr.Header
        Write-SettingsFile $spHdr $hdrEntries
        $hdrLines = @(([IO.File]::ReadAllText($spHdr)) -split "`r`n")
        $mHdrOff = New-F1SettingsModel $schema (Read-SettingsFile $spHdr) $locEn @{}
        & $check (($hdrLines -ccontains 'XIAOHU_HDR=0') -and -not ($hdrLines | Where-Object { $_ -match '^XIAOHU_HDR_(MAX_NITS|PAPER_WHITE)=.+' }) -and $mHdrOff.ItemsById['hdr'].CurrentId -eq 'off' -and $mHdrOff.ItemsById['hdr_peak'].CurrentId -eq 'auto' -and $mHdrOff.ItemsById['hdr_paper_white'].CurrentId -eq 'default') 'hdr=off writes XIAOHU_HDR=0; Auto and the default paper white write no value'
        [IO.File]::WriteAllText($spHdr, "VICTORY_HDR=1`r`nXIAOHU_HDR_PAPER_WHITE=150`r`n", (New-Object Text.UTF8Encoding($false)))
        $mHdrLegacy = New-F1SettingsModel $schema (Read-SettingsFile $spHdr) $locEn @{}
        & $check ($mHdrLegacy.ItemsById['hdr'].CurrentId -eq 'on' -and $mHdrLegacy.ItemsById['hdr_paper_white'].CurrentId -eq 'default') 'hand-added VICTORY_HDR=1 reads as hdr=on; XIAOHU_HDR_PAPER_WHITE=150 reads as the default'

        # Verify vsync=off round-trip and legacy XIAOHU_TEARING=0 detection when XIAOHU_VSYNC is absent.
        Apply-F1SettingToEntries $model1.ItemsById['vsync'].Spec 'off' $reEntries $model1.Header
        Write-SettingsFile $sp $reEntries
        $mVsyncOff = New-F1SettingsModel $schema (Read-SettingsFile $sp) $locEn @{}
        & $check ($mVsyncOff.ItemsById['vsync'].CurrentId -eq 'off') 'vsync=off round-trips via XIAOHU_VSYNC=0'

        # Verify saving fps_pill, frame_generation, and frame_rate clears stale XIAOHU_* aliases in victory-settings.txt.
        $aliasDir = Join-Path $tmp 'xiaohu-alias-clear'
        New-Item -ItemType Directory -Force -Path $aliasDir | Out-Null
        $spAlias = Join-Path $aliasDir $SettingsName
        $aliasSeed = @(
            'XIAOHU_FPS_LINE=1',
            'XIAOHU_FRAMEGEN=1',
            'XIAOHU_FRAMEGEN_X=4',
            'XIAOHU_FRAME_INTERVAL_MS=33',
            'XIAOHU_RT_COUNTERS=1'
        ) -join "`r`n"
        [IO.File]::WriteAllText($spAlias, ($aliasSeed + "`r`n"), (New-Object Text.UTF8Encoding($false)))
        $aliasEntries = Read-SettingsFile $spAlias
        Apply-F1SettingToEntries $model0.ItemsById['fps_pill'].Spec 'off' $aliasEntries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['frame_generation'].Spec 'off' $aliasEntries $model0.Header
        Apply-F1SettingToEntries $model0.ItemsById['frame_rate'].Spec 'uncapped' $aliasEntries $model0.Header
        Write-SettingsFile $spAlias $aliasEntries
        $aliasLines = @(([IO.File]::ReadAllText($spAlias)) -split "`r`n")
        & $check (($aliasLines -ccontains 'VICTORY_FPS_LINE=0') -and ($aliasLines -ccontains 'XIAOHU_FPS_LINE=') -and
            ($aliasLines -ccontains 'VICTORY_MENU_FRAMEGEN=0') -and ($aliasLines -ccontains 'XIAOHU_FRAMEGEN=') -and ($aliasLines -ccontains 'XIAOHU_FRAMEGEN_X=') -and
            ($aliasLines -ccontains 'VICTORY_FRAME_INTERVAL_MS=0') -and ($aliasLines -ccontains 'XIAOHU_FRAME_INTERVAL_MS=') -and
            ($aliasLines -ccontains 'XIAOHU_RT_COUNTERS=1')) 'Apply-F1SettingToEntries clears stale XIAOHU_FPS_LINE, XIAOHU_FRAMEGEN/_X, and XIAOHU_FRAME_INTERVAL_MS on save'
        # A frame-rate cap by number is written as that number, takes back the wait-free interval of "uncapped", and reads back.
        foreach ($capId in @('40', '90', '120')) {
            Apply-F1SettingToEntries $model0.ItemsById['frame_rate'].Spec $capId $aliasEntries $model0.Header
            Write-SettingsFile $spAlias $aliasEntries
            $capLines = @(([IO.File]::ReadAllText($spAlias)) -split "`r`n")
            $capBack = (New-F1SettingsModel $schema (Read-SettingsFile $spAlias) $locEn @{}).ItemsById['frame_rate'].CurrentId
            & $check (($capLines -ccontains "VICTORY_MENU_FPS=$capId") -and ($capLines -cnotcontains 'VICTORY_FRAME_INTERVAL_MS=0') -and $capBack -eq $capId) "frame_rate=$capId is written and reads back"
        }
        $spLegacy = Join-Path $tmp 'legacy-tearing.txt'
        [IO.File]::WriteAllText($spLegacy, "XIAOHU_TEARING=0`r`n", (New-Object Text.UTF8Encoding($false)))
        $mLegacyVsync = New-F1SettingsModel $schema (Read-SettingsFile $spLegacy) $locEn @{}
        & $check ($mLegacyVsync.ItemsById['vsync'].CurrentId -eq 'on') 'legacy XIAOHU_TEARING=0 reflects as vsync=on when XIAOHU_VSYNC is unset'

        # Verify upscaler off -> default clears stale VICTORY_MENU_DLSS=off cleanly.
        Apply-F1SettingToEntries $model1.ItemsById['upscaler'].Spec 'off' $reEntries $model1.Header
        Write-SettingsFile $sp $reEntries
        $mOff = New-F1SettingsModel $schema (Read-SettingsFile $sp) $locEn @{}
        & $check ($mOff.ItemsById['upscaler'].CurrentId -eq 'off') 'upscaler=off round-trips via VICTORY_MENU_DLSS=off'
        & $check (($mOff.FgNeedsUpscalerHint -match 'frame generation needs an upscaler') -and ($mOff.ItemsById['frame_generation'].Hint -match 'frame generation needs an upscaler')) 'upscaler=off with frame_generation=4x surfaces frame-generation-needs-upscaler hint on model and item'
        $mOffIntel = New-F1SettingsModel $schema (Read-SettingsFile $sp) $locEn @{} 'Intel(R) Arc(TM) B580 Graphics'
        & $check ($mOffIntel.FgNeedsUpscalerHint -match 'frame generation needs an upscaler') 'frame-generation-needs-upscaler hint also surfaces on Intel model'
        $reEntries2 = Read-SettingsFile $sp
        Apply-F1SettingToEntries $mOff.ItemsById['upscaler'].Spec 'default' $reEntries2 $mOff.Header
        Write-SettingsFile $sp $reEntries2
        $mDef = New-F1SettingsModel $schema (Read-SettingsFile $sp) $locEn @{}
        & $check ($mDef.ItemsById['upscaler'].CurrentId -eq 'default') 'upscaler=default clears stale VICTORY_MENU_DLSS=off cleanly'
        & $check ((-not $mDef.FgNeedsUpscalerHint) -and (-not $mDef.ItemsById['frame_generation'].Hint)) 'restoring upscaler clears frame-generation-needs-upscaler hint'
        # Ray tracing on a card under 10 GB: a hint only, no setting written.
        # Cards without mesh shaders are told so; cards that have them, and unknown names, are not.
        $noMesh = @('NVIDIA GeForce GTX 1060 6GB', 'NVIDIA GeForce GTX 1080 Ti', 'NVIDIA GeForce GTX 970', 'NVIDIA GeForce GT 1030', 'AMD Radeon RX 5700 XT', 'AMD Radeon RX 5500M', 'AMD Radeon RX 580', 'Radeon RX Vega 56', 'Intel(R) UHD Graphics 770')
        $hasMesh = @('', 'NVIDIA GeForce GTX 1650', 'NVIDIA GeForce GTX 1660 Ti', 'NVIDIA GeForce RTX 2060', 'NVIDIA GeForce RTX 4070', 'AMD Radeon RX 6600', 'AMD Radeon RX 7900 XTX', 'AMD Radeon(TM) Graphics', 'Intel(R) Arc(TM) A770 Graphics')
        & $check ((@($noMesh | Where-Object { -not (Get-NoMeshShaderAdvice $_) }).Count -eq 0) -and
            (@($hasMesh | Where-Object { Get-NoMeshShaderAdvice $_ }).Count -eq 0)) 'mesh shader advice: only cards known to lack them'
        & $check (((Get-RtSmallCardHint 'on' 8188) -match 'ray tracing off frees card memory for textures') -and
            (-not (Get-RtSmallCardHint 'off' 8188)) -and (-not (Get-RtSmallCardHint 'on' 12282)) -and
            (-not (Get-RtSmallCardHint 'on' 0)) -and (-not (Get-RtSmallCardHint 'default' 8188))) 'ray-tracing small-card hint: on + under 10 GB only'
        # RTX 50: Default means on, so the hint stands there too.
        & $check (((Get-RtSmallCardHint 'default' 8151 10000 7000 $true) -match '^Default turns ray tracing on.*frees card memory') -and
            (-not (Get-RtSmallCardHint 'default' 12010 10000 7000 $true)) -and (-not (Get-RtSmallCardHint 'off' 8151 10000 7000 $true)) -and
            (-not (Get-RtSmallCardHint 'default' 0 10000 7000 $true))) 'ray-tracing small-card hint: Default on an RTX 50 under 10 GB says it too'
        $rtOwn = @('NVIDIA GeForce RTX 5060', 'NVIDIA GeForce RTX 5070 Laptop GPU', 'NVIDIA GeForce RTX 5090', 'NVIDIA RTX PRO 6000 Blackwell Workstation Edition')
        $rtNotOwn = @('', 'NVIDIA GeForce RTX 4070', 'NVIDIA GeForce RTX 2060', 'Quadro RTX 5000', 'NVIDIA RTX 5000 Ada Generation', 'NVIDIA GeForce GTX 1660', 'AMD Radeon RX 9070')
        $rtOwnWrong = @($rtOwn | Where-Object { -not (Test-RtOnByItself $_) }) + @($rtNotOwn | Where-Object { Test-RtOnByItself $_ })
        & $check ($rtOwnWrong.Count -eq 0 -and
            (Get-RtOnByItselfNote 'NVIDIA GeForce RTX 5060' 8151 $false) -match 'on by itself.*8151 MB' -and
            (Get-RtOnByItselfNote 'NVIDIA GeForce RTX 5070' 12010 $true) -match '^12 GB profile note' -and
            (-not (Get-RtOnByItselfNote 'NVIDIA GeForce RTX 5070' 12010 $false)) -and (-not (Get-RtOnByItselfNote 'NVIDIA GeForce RTX 5060' 0 $false)) -and
            (-not (Get-RtOnByItselfNote 'NVIDIA GeForce RTX 4070' 12010 $true)) -and (-not (Get-RtOnByItselfNote 'NVIDIA GeForce RTX 4060' 8188 $false))) "the start tells only RTX 50 cards with little memory that ray tracing is on by itself ($($rtOwnWrong -join '; '))"
        $rtHintEntries = Read-SettingsFile (Join-Path $tmp 'rt-hint-none.txt')
        Apply-F1SettingToEntries $model0.ItemsById['ray_tracing'].Spec 'on' $rtHintEntries $model0.Header
        $rtEntriesBefore = @($rtHintEntries) | ConvertTo-Json -Compress -Depth 4
        $mRt8 = New-F1SettingsModel $schema $rtHintEntries $locEn @{} 'NVIDIA GeForce RTX 5060' -CardMB 8188
        $mRt12 = New-F1SettingsModel $schema $rtHintEntries $locEn @{} 'NVIDIA GeForce RTX 4070' -CardMB 12282
        $mRtUnknown = New-F1SettingsModel $schema $rtHintEntries $locEn @{}
        $rtEntriesAfter = @($rtHintEntries) | ConvertTo-Json -Compress -Depth 4
        & $check (($mRt8.ItemsById['ray_tracing'].CurrentId -eq 'on') -and ($mRt8.ItemsById['ray_tracing'].Hint -match 'under 10 GB') -and
            (-not $mRt12.ItemsById['ray_tracing'].Hint) -and (-not $mRtUnknown.ItemsById['ray_tracing'].Hint) -and
            ($rtEntriesBefore -ceq $rtEntriesAfter)) 'ray-tracing small-card hint on the 8 GB model row only, entries untouched'
        & $check (((Get-FgNeedsUpscalerHint 'off' '2x') -match 'frame generation needs an upscaler') -and (-not (Get-FgNeedsUpscalerHint 'off' 'off')) -and (-not (Get-FgNeedsUpscalerHint 'off' 'default')) -and (-not (Get-FgNeedsUpscalerHint 'fsr' '2x'))) 'Get-FgNeedsUpscalerHint fires only when upscaler=off and frame_generation is enabled'
        $xhDir = Join-Path $tmp 'xess-hint'
        New-Item -ItemType Directory -Force (Join-Path $xhDir 'full\xess'), (Join-Path $xhDir 'none') | Out-Null
        [IO.File]::WriteAllText((Join-Path $xhDir 'full\xess\libxess.dll'), 'x')
        & $check (((Get-XessFileHint 'xess' (Join-Path $xhDir 'none')) -match 'Get-Intel-XeSS.cmd') -and (-not (Get-XessFileHint 'xess' (Join-Path $xhDir 'full'))) -and
            (-not (Get-XessFileHint 'fsr' (Join-Path $xhDir 'none'))) -and (-not (Get-XessFileHint 'xess' ''))) 'Get-XessFileHint fires only when XeSS is chosen and libxess.dll is missing'
        # Dedicated 6 GB card profile (opt-in, default OFF) + better 6 GB / 8 GB advice tests.
        & $check (((Get-RtSmallCardHint 'on' 6144) -match 'turn ray tracing off first') -and ((Get-RtSmallCardHint 'on' 6144) -match 'frame generation off') -and ((Get-RtSmallCardHint 'on' 8188) -match 'Texture Detail')) 'Get-RtSmallCardHint differentiates 6 GB (RT off first + FG off) and 8 GB advice'
        & $check (((Get-FgSmallCardHint '2x' 6144) -match 'turn ray tracing off first') -and ((Get-FgSmallCardHint '2x' 6144) -match 'turn frame generation off') -and ((Get-FgSmallCardHint '4x' 8188) -match 'capped at 2x') -and ((Get-FgSmallCardHint '2x' 8188) -match 'Series S 1080p') -and (-not (Get-FgSmallCardHint 'off' 6144)) -and (-not (Get-FgSmallCardHint '2x' 12288)) -and (-not (Get-FgSmallCardHint '2x' 0))) 'Get-FgSmallCardHint warns 6 GB cards, notes 8 GB 2x cap, and leaves 12 GB+ / off / unknown empty'
        $fgHintEntries = Read-SettingsFile (Join-Path $tmp 'fg-hint-6gb.txt')
        Apply-F1SettingToEntries $model0.ItemsById['frame_generation'].Spec '2x' $fgHintEntries $model0.Header
        $mFg6 = New-F1SettingsModel $schema $fgHintEntries $locEn @{} 'NVIDIA GeForce RTX 4050 Laptop GPU' -CardMB 6144
        $mFg12 = New-F1SettingsModel $schema $fgHintEntries $locEn @{} 'NVIDIA GeForce RTX 4070' -CardMB 12282
        & $check (($mFg6.ItemsById['frame_generation'].Hint -match '6 GB card') -and (-not $mFg12.ItemsById['frame_generation'].Hint)) 'F1 model surfaces 6 GB frame-generation hint on 6 GB card only'
        $capHint = {
            param([string]$Card, [int64]$MB, [string]$By, [string]$Keep, [string]$NoCap)
            $e = Read-SettingsFile (Join-Path $tmp 'fg-hint-cap.txt')
            Apply-F1SettingToEntries $model0.ItemsById['frame_generation'].Spec '4x' $e $model0.Header
            Apply-F1SettingToEntries $model0.ItemsById['frame_generator'].Spec $By $e $model0.Header
            $names = @{ XIAOHU_FG_SAVED_X = $Keep; XIAOHU_FG_NO_8GB_CAP = $NoCap }
            $before = @{}
            foreach ($n in $names.Keys) { $before[$n] = [Environment]::GetEnvironmentVariable($n); [Environment]::SetEnvironmentVariable($n, $names[$n]) }
            try { [bool]((New-F1SettingsModel $schema $e $locEn @{} $Card -CardMB $MB).ItemsById['frame_generation'].Hint -match 'capped at 2x') }
            finally { foreach ($n in $before.Keys) { [Environment]::SetEnvironmentVariable($n, $before[$n]) } }
        }
        $rtx = 'NVIDIA GeForce RTX 4060'; $rx = 'AMD Radeon RX 7600'
        & $check ((& $capHint $rtx 8188 'default' '1' '') -and (& $capHint $rtx 8188 'default' '' '') -and -not (& $capHint $rtx 8188 'default' '1' '1') -and
            -not (& $capHint $rtx 8188 'mvfg' '1' '') -and -not (& $capHint $rx 8176 'default' '1' '') -and -not (& $capHint $rtx 9216 'default' '' '')) 'The 8 GB hint says capped at 2x where the start caps it, and only there'
        & $check ((-not (Test-Card6ProfileSwitch '0')) -and (-not (Test-Card6ProfileSwitch 'off')) -and (Test-Card6ProfileSwitch '1') -and (Test-Card6ProfileSwitch 'on')) 'Test-Card6ProfileSwitch parses opt-in values and defaults off'
        & $check ((Get-RecommendedNvidiaShaderHeapMB 6144) -eq 1024 -and (Get-RecommendedNvidiaShaderHeapMB 8192) -eq 2048 -and (Get-RecommendedNvidiaShaderHeapMB 12288) -eq 2048 -and (Get-RecommendedNvidiaShaderHeapMB 0) -eq 2048) 'Get-RecommendedNvidiaShaderHeapMB selects 1024 MiB for 6 GB cards and 2048 MiB for 8 GB+ / unknown'
        $shCard = { param($n, $mb) [pscustomobject]@{ Name = $n; DedicatedMB = [int64]$mb } }
        & $check ((Resolve-NvidiaShaderHeapMB $false 2048 (& $shCard 'NVIDIA GeForce RTX 3050 6GB Laptop GPU' 6144) $false) -eq 1024 -and
            (Resolve-NvidiaShaderHeapMB $false 2048 (& $shCard 'NVIDIA GeForce RTX 4060' 8188) $false) -eq 2048 -and
            (Resolve-NvidiaShaderHeapMB $true 2048 (& $shCard 'NVIDIA GeForce RTX 3050 6GB Laptop GPU' 6144) $false) -eq 2048 -and
            (Resolve-NvidiaShaderHeapMB $false 2048 (& $shCard 'NVIDIA GeForce RTX 4070' 6144) $true) -eq 2048 -and
            (Resolve-NvidiaShaderHeapMB $false 2048 (& $shCard 'AMD Radeon RX 6500 XT' 4096) $false) -eq 2048 -and
            (Resolve-NvidiaShaderHeapMB $false 2048 $null $false) -eq 2048) 'Fix-NVIDIA-ShaderHeap.cmd started by hand sets 1024 MiB on a 6 GB card, or the size named'
        $adv6Off = Get-VramCardAdvice 6144 $true '(auto)' $false
        $adv6On = Get-VramCardAdvice 6144 $true '(auto)' $true
        $adv4 = Get-VramCardAdvice 4096 $true '(auto)' $false
        & $check (($adv4 -match '4 GB class') -and ($adv4 -match 'about 3440 MB') -and ($adv4 -match '1280x720') -and ($adv6Off -match 'about 5160 MB') -and ($adv6Off -notmatch '4 GB class')) 'Get-VramCardAdvice says a 4 GB card is under what the game needs and names what Windows leaves'
        $advOwn = Get-VramCardAdvice 512 $true '(auto)' $false
        & $check (($advOwn -match 'integrated graphics') -and ($advOwn -notmatch 'Windows leaves')) 'Get-VramCardAdvice does not count integrated graphics as a 4 GB card'
        $adv8 = Get-VramCardAdvice 8188 $true '(auto)' $false
        $adv12 = Get-VramCardAdvice 12288 $false '' $false
        & $check (($adv6Off -match 'ray tracing off first') -and ($adv6Off -match 'frame generation off') -and ($adv6Off -match 'XIAOHU_TEXTURE_DETAIL=1') -and ($adv6Off -match '2500 MB') -and ($adv6Off -match '1024 MiB') -and ($adv6Off -match '6 GB card profile: off') -and ($adv6On -match '6 GB card profile: on')) 'Get-VramCardAdvice gives dedicated 6 GB advice and opt-in profile status'
        & $check (($adv8 -match '8 GB class') -and ($adv8 -match 'ray tracing off first') -and ($adv8 -match '2x max') -and ($adv8 -match 'Texture Detail') -and ($adv8 -match '2500 MB') -and ($adv12 -eq '')) 'Get-VramCardAdvice gives improved 8 GB advice and leaves 12 GB+ untouched'
        $chk6Read = @{ RamMB = 32768; CommitMB = 65536; TotalCommitMB = 65536; PageDrives = @(); DataDrive = ''; GameDrive = ''; FreeMB = @{}; Hags = 'on'; OnBattery = $false; PowerSaver = $false; Cold = $false; NvHeap = $null; DriverAdvice = $null }
        $chk6Fg = @(Format-LaunchChecks $chk6Read $true 6144 $true '(auto)' $false)
        $chk6OptIn = @(Format-LaunchChecks $chk6Read $false 6144 $true '(auto)' $true)
        & $check (($chk6Fg | Where-Object { $_ -match '^6 GB card \+ frame generation:' }).Count -eq 1 -and ($chk6OptIn | Where-Object { $_ -match '^6 GB card \+ frame generation:' }).Count -eq 0) 'Format-LaunchChecks warns on 6 GB + FG when opt-in 6 GB profile is off'
        $stick = { param($bank, $slot, $form = 8, $type = 34) [pscustomobject]@{ BankLabel = $bank; DeviceLocator = $slot; Capacity = [int64]16GB; FormFactor = $form; SMBIOSMemoryType = $type } }
        $chOne = Get-MemoryChannelAdvice @(& $stick 'BANK 0' 'DIMM 1')
        $chSame = Get-MemoryChannelAdvice @((& $stick 'BANK 0' 'ChannelA-DIMM0'), (& $stick 'BANK 1' 'ChannelA-DIMM1'))
        & $check (($chOne -like 'RAM in single channel: this PC has one memory stick (16 GB)*') -and ($chSame -like 'RAM in single channel: all 2 memory sticks*')) 'Get-MemoryChannelAdvice names one stick and two sticks on one channel'
        $chQuiet = @(
            (Get-MemoryChannelAdvice @((& $stick 'P0 CHANNEL A' 'DIMMA2'), (& $stick 'P0 CHANNEL B' 'DIMMB2'))),
            (Get-MemoryChannelAdvice @((& $stick 'BANK 0' 'Controller0-ChannelA-DIMM1'), (& $stick 'BANK 0' 'Controller1-ChannelA-DIMM1'))),
            (Get-MemoryChannelAdvice @((& $stick 'BANK 0' 'DIMM 0'), (& $stick 'BANK 1' 'DIMM 1'))),
            (Get-MemoryChannelAdvice @((& $stick 'P0 CHANNEL A' 'DIMM_B1'), (& $stick 'P0 CHANNEL A' 'DIMM_A1'))),
            (Get-MemoryChannelAdvice @(& $stick 'BANK 0' 'Onboard' 12 35)), (Get-MemoryChannelAdvice @(& $stick 'BANK 0' 'Onboard' 0)), (Get-MemoryChannelAdvice @()))
        & $check (@($chQuiet | Where-Object { $_ }).Count -eq 0) 'Get-MemoryChannelAdvice is quiet for two channels, unclear slot names and soldered memory'
        $rpl = 'Intel64 Family 6 Model 183 Stepping 1'
        & $check ((Get-IntelMicrocodeAdvice '13th Gen Intel(R) Core(TM) i7-13700K' $rpl 0x11D) -like '*microcode (0x11D)*0x12B*BIOS*' -and (Get-IntelMicrocodeAdvice 'Intel(R) Core(TM) i5-14600' $rpl 0x129)) 'Get-IntelMicrocodeAdvice names old microcode on 13th and 14th generation desktop processors'
        $mcQuiet = @((Get-IntelMicrocodeAdvice 'Intel(R) Core(TM) i9-14900K' $rpl 0x12B), (Get-IntelMicrocodeAdvice 'Intel(R) Core(TM) i9-14900K' $rpl 0), (Get-IntelMicrocodeAdvice 'Intel(R) Core(TM) i9-14900HX' $rpl 0x11D),
            (Get-IntelMicrocodeAdvice '12th Gen Intel(R) Core(TM) i7-12700K' 'Intel64 Family 6 Model 151 Stepping 2' 0x26), (Get-IntelMicrocodeAdvice 'AMD Ryzen 7 9800X3D 8-Core Processor' 'AMD64 Family 26 Model 68 Stepping 0' 0x0B404032))
        & $check (@($mcQuiet | Where-Object { $_ }).Count -eq 0 -and (ConvertFrom-MicrocodeBytes ([byte[]](0, 0, 0, 0, 0x2B, 1, 0, 0))) -eq 0x12B -and (ConvertFrom-MicrocodeBytes ([byte[]](0x2B, 1, 0, 0))) -eq 0x12B -and (ConvertFrom-MicrocodeBytes $null) -eq 0) 'Get-IntelMicrocodeAdvice is quiet with new microcode, laptops, other processors; both registry forms are read'
        $chkPc = $chk6Read.Clone(); $chkPc.MemoryChannel = $chOne; $chkPc.Microcode = 'Processor: test'; $chkPc.SmartAppControl = $true
        $chkPcLines = @(Format-LaunchChecks $chkPc $false 16384 $false '')
        & $check ($chkPcLines.Count -eq 3 -and $chkPcLines[0] -like 'Smart App Control is on:*' -and $chkPcLines[1] -eq 'Processor: test' -and $chkPcLines[2] -eq $chOne) 'Format-LaunchChecks says Smart App Control, old microcode and single channel memory'
        $nv512_6gb = ConvertFrom-NvidiaShaderHeapOutput "victory.exe: in no profile, shader heap not set (the driver's 512 MiB)" $true 6144
        & $check ($nv512_6gb.NeedsFix -and $nv512_6gb.CanAutoFix -and $nv512_6gb.HeapTarget -eq 'Ours' -and $nv512_6gb.TargetMB -eq 1024 -and $nv512_6gb.Detail -like '*Fix Shader Heap (1 GB)*') 'ConvertFrom-NvidiaShaderHeapOutput recommends 1 GB (1024 MiB) shader heap on 6 GB cards'
        $nvExHeadless = ConvertFrom-NvidiaShaderHeapOutput "victory.exe: profile `"The Culling`", matched application `"victory.exe`" (lookup `"E:\vt\bench-junc\target\release\victory.exe`"), shader heap not set (the driver's 512 MiB)" $true 12288 'victory.exe'
        & $check ($nvExHeadless.Checked -and $nvExHeadless.NeedsFix -and -not $nvExHeadless.CanAutoFix -and $nvExHeadless.HeapTarget -eq 'Existing' -and $nvExHeadless.ProfileName -eq 'The Culling' -and $nvExHeadless.Detail -like '*The Culling*-AllowExistingProfile*') 'ConvertFrom-NvidiaShaderHeapOutput flags foreign NVIDIA profile as Existing with both choices and CanAutoFix=false'
        $nvPathHeadless = ConvertFrom-NvidiaShaderHeapOutput "E:\vt\bench-junc\target\release\victory.exe: profile `"Path Profile`", matched application `"E:\vt\bench-junc\target\release\victory.exe`" (lookup `"E:\vt\bench-junc\target\release\victory.exe`"), shader heap not set (the driver's 512 MiB)`nE:\vt\bench-junc\target\release\victory.exe: the basename lookup did not identify the same profile. ``nv-profile --mb`` uses basenames; check the application's path in NVIDIA Profile Inspector instead." $true 12288 'victory.exe'
        & $check ($nvPathHeadless.Checked -and $nvPathHeadless.NeedsFix -and -not $nvPathHeadless.CanAutoFix -and $nvPathHeadless.HeapTarget -eq 'ByPath' -and $nvPathHeadless.HeapMB -eq 512 -and $nvPathHeadless.Detail -like '*NVIDIA Profile Inspector*') 'ConvertFrom-NvidiaShaderHeapOutput flags full-path junction mismatch as ByPath'
        $nvLegacyHeadless = ConvertFrom-NvidiaShaderHeapOutput "victory.exe: profile `"Victory (shader heap)`", shader heap not set (the driver's 512 MiB)" $true 12288 'victory.exe'
        & $check ($nvLegacyHeadless.Checked -and $nvLegacyHeadless.NeedsFix -and $nvLegacyHeadless.CanAutoFix -and $nvLegacyHeadless.HeapTarget -eq 'Ours') 'ConvertFrom-NvidiaShaderHeapOutput treats legacy Victory (shader heap) profile as Ours'
        $cmdBare = Format-PowerShellNvHeapCommand 'E:\vt\bench-junc\target\release\victory.exe' 2048 -AllowExistingProfile
        $cmdQuoted = Format-PowerShellNvHeapCommand "C:\My Games\O'Neil\victory.exe" 1024 -AllowExistingProfile
        & $check ($cmdBare -ceq 'E:\vt\bench-junc\target\release\victory.exe nv-profile --mb 2048 --allow-existing-profile' -and $cmdQuoted -ceq "& 'C:\My Games\O''Neil\victory.exe' nv-profile --mb 1024 --allow-existing-profile") 'Format-PowerShellNvHeapCommand quotes paths safely and appends --allow-existing-profile'
        & $check ((Test-StablePathEnabled '1' '0') -and -not (Test-StablePathEnabled '0' '1') -and (Test-StablePathEnabled '' 'yes') -and -not (Test-StablePathEnabled '' '')) 'Test-StablePathEnabled prefers XIAOHU_STABLE_PATH over VICTORY_STABLE_PATH'
        # Opt-in 6 GB bundle write + Resolve-LauncherPlayLaunch default-off invariance & opt-in behavior.
        $c6Dir = Join-Path $tmp 'card6'
        New-Item -ItemType Directory -Force $c6Dir | Out-Null
        $c6Path = Join-Path $c6Dir $SettingsName
        [IO.File]::WriteAllText($c6Path, "# user comment`r`nXIAOHU_RT_COUNTERS=1`r`n", (New-Object Text.UTF8Encoding($false)))
        $prevC6 = $env:XIAOHU_CARD6_PROFILE; $prevVc6 = $env:VICTORY_CARD6_PROFILE
        $env:XIAOHU_CARD6_PROFILE = ''; $env:VICTORY_CARD6_PROFILE = ''
        try {
            $playOff = Resolve-LauncherPlayLaunch -SettingsPath $c6Path -Mode '3' -NoWrite
            & $check ((-not $playOff.Env.ContainsKey('XIAOHU_CARD6_PROFILE')) -and (-not $playOff.Env.ContainsKey('XIAOHU_STREAM_BUDGET')) -and (-not $playOff.Env.ContainsKey('XIAOHU_TEXTURE_DETAIL'))) 'Resolve-LauncherPlayLaunch changes nothing when XIAOHU_CARD6_PROFILE is off'
            $c6Entries = Read-SettingsFile $c6Path
            $null = Apply-Card6ProfileToEntries $c6Entries
            Write-SettingsFile $c6Path $c6Entries
            $c6Map = Get-EntriesKeyMap (Read-SettingsFile $c6Path)
            $c6Raw = [IO.File]::ReadAllText($c6Path)
            & $check (($c6Map['XIAOHU_CARD6_PROFILE'] -eq '1') -and ($c6Map['VICTORY_MENU_CONSOLE'] -eq 'series-s') -and ($c6Map['VICTORY_HW_RT'] -eq '0') -and ($c6Map['VICTORY_MENU_FRAMEGEN'] -eq '0') -and ($c6Map['XIAOHU_TEXTURE_DETAIL'] -eq '1') -and ($c6Map['XIAOHU_STREAM_BUDGET'] -eq '2500') -and ($c6Map['VICTORY_MENU_DLSS'] -eq 'performance') -and ($c6Map['XIAOHU_RT_COUNTERS'] -eq '1') -and ($c6Raw -match '# user comment')) 'Apply-Card6ProfileToEntries writes full opt-in 6 GB bundle while preserving comments and foreign keys'
            $env:XIAOHU_CARD6_PROFILE = '1'
            $c6EnvDir = Join-Path $tmp 'card6-env'
            New-Item -ItemType Directory -Force $c6EnvDir | Out-Null
            $c6EnvPath = Join-Path $c6EnvDir $SettingsName
            [IO.File]::WriteAllText($c6EnvPath, "XIAOHU_STREAM_BUDGET=2800`r`n", (New-Object Text.UTF8Encoding($false)))
            $playOn = Resolve-LauncherPlayLaunch -SettingsPath $c6EnvPath -Mode '7' -NoWrite
            & $check (($playOn.Env['XIAOHU_CARD6_PROFILE'] -eq '1') -and ($playOn.Env['XIAOHU_HW_RT'] -eq '0') -and ($playOn.Env['XIAOHU_FRAME_GENERATION'] -eq 'off') -and ($playOn.Env['XIAOHU_TEXTURE_DETAIL'] -eq '1') -and (-not $playOn.Env.ContainsKey('XIAOHU_STREAM_BUDGET'))) 'Resolve-LauncherPlayLaunch applies opt-in XIAOHU_CARD6_PROFILE=1 defaults without overriding explicit user keys'
        } finally {
            if ($null -eq $prevC6) { Remove-Item Env:XIAOHU_CARD6_PROFILE -ErrorAction SilentlyContinue } else { $env:XIAOHU_CARD6_PROFILE = $prevC6 }
            if ($null -eq $prevVc6) { Remove-Item Env:VICTORY_CARD6_PROFILE -ErrorAction SilentlyContinue } else { $env:VICTORY_CARD6_PROFILE = $prevVc6 }
        }

        # 7. Old launcher.ini fallback & one-time migration (keeping mode=7 untouched).
        $migDir = Join-Path $tmp 'migrate'
        New-Item -ItemType Directory -Force $migDir | Out-Null
        Write-LauncherIni $migDir @{ mode = '7'; ray_tracing = 'on'; victory_mnk = 'mapper' }
        $migIni = Read-LauncherIni $migDir
        $migEntries = Read-SettingsFile (Join-Path $migDir $SettingsName)
        $migModel = New-F1SettingsModel $schema $migEntries $locEn $migIni
        & $check ($migModel.ItemsById['ray_tracing'].CurrentId -eq 'on' -and $migModel.ItemsById['ray_tracing'].FromLegacyIni -and $migModel.ItemsById['mnk_mode'].CurrentId -eq 'mapper' -and $migModel.ItemsById['mnk_mode'].FromLegacyIni) 'legacy launcher.ini values read as fallback when absent from victory-settings.txt'
        $movedCount = Invoke-LegacyIniMigration $migDir $migModel $migEntries
        $iniAfter = Read-LauncherIni $migDir
        $afterMigModel = New-F1SettingsModel $schema (Read-SettingsFile (Join-Path $migDir $SettingsName)) $locEn $iniAfter
        & $check ($movedCount -eq 2 -and $iniAfter['mode'] -eq '7' -and (-not $iniAfter.ContainsKey('ray_tracing')) -and (-not $iniAfter.ContainsKey('victory_mnk'))) 'legacy launcher.ini keys migrated once and removed while preserving mode=7'
        & $check ($afterMigModel.ItemsById['ray_tracing'].CurrentId -eq 'on' -and (-not $afterMigModel.ItemsById['ray_tracing'].FromLegacyIni) -and $afterMigModel.ItemsById['mnk_mode'].CurrentId -eq 'mapper') 'migrated settings now read from victory-settings.txt as single source of truth'

        & $check ((ConvertFrom-NvidiaShaderHeapOutput "victory.exe: in no profile, shader heap not set (the driver's 512 MiB)" $true 6144).TargetMB -eq 1024 -and (ConvertFrom-NvidiaShaderHeapOutput "victory.exe: in no profile, shader heap not set (the driver's 512 MiB)" $true 8192).TargetMB -eq 2048 -and (ConvertFrom-NvidiaShaderHeapOutput "victory.exe: in no profile, shader heap 2048 MiB (0x80000000)" $true 6144).NeedsFix -eq $false) 'a 6 GB card is offered 1024 MiB of shader heap, an 8 GB card 2048, and 2048 set before stays'
        & $check ([IO.File]::ReadAllText((Join-Path $scripts 'play-foxhound.ps1')) -match '-GpuName \$gpuName -CardMB \$realMB' ) 'the start gives the shader heap step the size of the card'
        $g6Raw = [IO.File]::ReadAllText((Join-Path $scripts 'play-gta6-framegen.ps1'))
        & $check ($g6Raw -notmatch 'PriorityClass' -and $g6Raw -notmatch 'VICTORY_PIPELINE_WORKERS') 'no mode raises the priority itself or takes shader workers away'
        # A zip with one folder around everything installs like one without it; two folders stay as they are.
        $zipIn = {
            param([string]$Name, [string[]]$Files)
            $zp = Join-Path $tmp "$Name.zip"
            Add-Type -AssemblyName System.IO.Compression
            $zs = [IO.File]::Open($zp, [IO.FileMode]::Create)
            $za = New-Object IO.Compression.ZipArchive($zs, [IO.Compression.ZipArchiveMode]::Create)
            try { foreach ($zf in $Files) { $st = $za.CreateEntry($zf).Open(); $st.WriteByte(1); $st.Dispose() } } finally { $za.Dispose(); $zs.Dispose() }
            $res = Install-ModFromPath -SourcePath $zp -TargetModsDir (Join-Path $tmp "$Name-mods") -DateStamp '2026-12-24'
            "$($res.Ok): $(@($res.Installed | Sort-Object) -join ' ')"
        }
        $zipBad = @(
            @('mods inside', 'True: cfg\x.ini x.asi', (& $zipIn 'outer1' @('MyMod-1.2/mods/x.asi', 'MyMod-1.2/mods/cfg/x.ini', 'MyMod-1.2/readme.txt', '__MACOSX/MyMod-1.2/._x'))),
            @('dll inside', 'True: x.dll', (& $zipIn 'outer2' @('MyMod/x.dll', 'MyMod/readme.txt'))),
            @('two folders', 'False: ', (& $zipIn 'outer3' @('A/x.dll', 'B/y.dll'))),
            @('no mod inside', 'False: ', (& $zipIn 'outer4' @('A/readme.txt'))),
            @('mods at the top', 'True: x.asi', (& $zipIn 'outer5' @('mods/x.asi')))
        ) | Where-Object { $_[1] -cne $_[2] } | ForEach-Object { "$($_[0]): '$($_[2])'" }
        & $check (@($zipBad).Count -eq 0) "'Add a mod' takes a zip with one folder around everything$(if ($zipBad) { ': ' + ($zipBad -join '; ') })"
        # The window's own log is no run of the game, and a host abort of today's wording is a crash.
        $lrRoot = Join-Path $tmp 'last-run-logs'
        $lrDir = Join-Path $lrRoot 'victory\logs'
        New-Item -ItemType Directory -Force $lrDir | Out-Null
        $lrRun = Join-Path $lrDir 'xiaohu-v3-20261224-200000-1.log'
        $lrOwn = Join-Path $lrDir 'launcher-leftover.log'
        [IO.File]::WriteAllText($lrRun, "start`r`nhost abort (the process ends with exit code 3, or 0xC0000409 if the C runtime reports it): a < b`r`n")
        [IO.File]::WriteAllText($lrOwn, "2026-12-24 decision=allow`r`n")
        (Get-Item -LiteralPath $lrRun).LastWriteTime = (Get-Date).AddMinutes(-5)
        & $check ((Find-LatestRunLog $lrRoot) -eq $lrRun) 'the newest run log is never the launcher''s own (launcher-*.log)'
        $lrSum = Read-LastRunSummary -LocalAppData $lrRoot
        & $check ($lrSum.Kind -eq 'crash' -and $lrSum.ExitCode -eq 3) "a host abort (exit code 3) reads as a crash (got $($lrSum.Kind) $($lrSum.ExitCode))"

        # Advice only where it is true: GPU scheduling for NVIDIA's own frame generation, and no preset without a reader.
        $hagsBad = @(
            @('NVIDIA GeForce RTX 4070', 'auto', $true), @('NVIDIA GeForce RTX 5060', 'auto', $true), @('NVIDIA GeForce RTX 3060', 'auto', $false),
            @('NVIDIA GeForce RTX 3060', 'dlss', $true), @('NVIDIA GeForce RTX 4070', 'fsr', $false), @('NVIDIA GeForce RTX 4070', 'mvfg', $false),
            @('AMD Radeon RX 6700 XT', 'auto', $false), @('Intel(R) Arc(TM) B580 Graphics', 'auto', $false)
        ) | Where-Object { (Test-NeedsHags $_[0] $_[1]) -ne $_[2] } | ForEach-Object { "$($_[0]) $($_[1])" }
        & $check (@($hagsBad).Count -eq 0) "GPU scheduling is asked for only where DLSS frame generation runs$(if ($hagsBad) { ': wrong for ' + ($hagsBad -join ', ') })"
        $hagsRead = @{ RamMB = 32768; CommitMB = 65536; TotalCommitMB = 65536; PageDrives = @(); DataDrive = ''; GameDrive = ''; FreeMB = @{}; Hags = 'off'; OnBattery = $false; PowerSaver = $false; Cold = $false; NvHeap = $null; DriverAdvice = $null }
        & $check (@(Format-LaunchChecks $hagsRead $true 12288 $false '' $false $true | Where-Object { $_ -like 'Hardware-accelerated GPU scheduling is off*' }).Count -eq 1 -and @(Format-LaunchChecks $hagsRead $true 12288 $false '' $false $false).Count -eq 0) 'Format-LaunchChecks leaves GPU scheduling out for AMD frame generation'
        & $check ((Test-ModeFrameGen '3') -and (Test-ModeFrameGen '7') -and -not (Test-ModeFrameGen '2') -and -not (Test-ModeFrameGen '16')) 'modes 2 and 16 start without frame generation'
        $srcDirs = @('crates', 'apps' | ForEach-Object { Join-Path $repo $_ } | Where-Object { Test-Path -LiteralPath $_ -PathType Container })
        if ($srcDirs.Count -eq 2) {
            # In a checkout: the switch of each preset is read by the engine, or by the start script that acts on it.
            $presetText = ([regex]::Match([IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1')), '(?s)\r?\n\$Presets = @\((.+?)\r?\n\)')).Groups[1].Value
            $presetNames = @([regex]::Matches($presetText, "Line = '((?:XIAOHU|VICTORY)_[A-Z0-9_]+)=") | ForEach-Object { $_.Groups[1].Value })
            $readers = [IO.File]::ReadAllText((Join-Path $scripts 'play-foxhound.ps1'))
            $dead = @($presetNames | Where-Object { $readers -notmatch "\`$menu\['$_'\]" })
            if ($dead.Count) {
                $rust = @(Get-ChildItem -LiteralPath $srcDirs -Recurse -Filter '*.rs' -File)
                $dead = @($dead | Where-Object { -not ($rust | Select-String -SimpleMatch "`"$_`"" -List | Select-Object -First 1) })
            }
            & $check ($presetNames.Count -ge 2 -and $dead.Count -eq 0) "every tester preset has a reader ($($presetNames -join ', '))$(if ($dead.Count) { ': none for ' + ($dead -join ', ') })"
        }

        # The folder of the compiled pipelines: a named one, saved before -More before the environment, else the cache's.
        $pdNames = 'XIAOHU_PIPELINE_CACHE_DIR', 'VICTORY_PIPELINE_CACHE_DIR'
        $pdOld = @{}; foreach ($k in $pdNames) { $pdOld[$k] = [Environment]::GetEnvironmentVariable($k); Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
        try {
            $pdOk = (Get-PipelinesDir 'C:\c' ([ordered]@{}) @{}) -eq 'C:\c\pipelines' -and (Get-PipelinesDir '' $null $null) -eq ''
            $env:VICTORY_PIPELINE_CACHE_DIR = '"D:\my pso"'
            $pdOk = $pdOk -and (Get-PipelinesDir 'C:\c' ([ordered]@{}) @{}) -eq 'D:\my pso' -and
                (Get-PipelinesDir 'C:\c' ([ordered]@{ XIAOHU_PIPELINE_CACHE_DIR = '' }) @{ VICTORY_PIPELINE_CACHE_DIR = 'E:\more' }) -eq 'E:\more' -and
                (Get-PipelinesDir 'C:\c' ([ordered]@{ XIAOHU_PIPELINE_CACHE_DIR = 'F:\saved' }) @{ VICTORY_PIPELINE_CACHE_DIR = 'E:\more' }) -eq 'F:\saved'
        } finally { foreach ($k in $pdNames) { if ($null -ne $pdOld[$k]) { Set-Item "Env:$k" $pdOld[$k] } else { Remove-Item "Env:$k" -ErrorAction SilentlyContinue } } }
        $pdMoved = Join-Path $tmp 'pipelines-elsewhere'
        New-Item -ItemType Directory -Force $pdMoved | Out-Null
        [IO.File]::WriteAllText((Join-Path $pdMoved 'preloaded-keys.txt'), ('c' * 64))
        & $check ($pdOk -and (Get-ShaderPreloadStatus -Hash ('c' * 64) -CacheDir $tmp -PipelinesDir $pdMoved).State -eq 'UpToDate' -and
            (Get-ShaderPreloadStatus -Hash ('c' * 64) -CacheDir $tmp).State -eq 'NotPreloaded') 'compiled pipelines moved with XIAOHU_PIPELINE_CACHE_DIR are looked for in that folder'

        # What a shader build and the status check are started with: what play-foxhound.ps1 hands to the game.
        $keyDir = Join-Path $tmp 'shader-key-env'
        New-Item -ItemType Directory -Force $keyDir | Out-Null
        $keyFile = Join-Path $keyDir $SettingsName
        $keyNames = 'VICTORY_NAN_SCRUB', 'XIAOHU_HW_RT', 'VICTORY_HW_RT', 'XIAOHU_HW_RT_DEFAULT', 'VICTORY_HW_RT_DEFAULT', 'VICTORY_LEAVE_OUT', 'XIAOHU_LEAVE_OUT', 'XIAOHU_AMD_GLASS_PREPASS', 'VICTORY_AMD_GLASS_PREPASS'
        $keyEnv = {
            param([string]$Lines, [bool]$Mode16 = $false, [string]$Card = 'NVIDIA GeForce RTX 5060', [hashtable]$Window = @{})
            [IO.File]::WriteAllText($keyFile, $Lines)
            $psi = New-Object Diagnostics.ProcessStartInfo($env:ComSpec, '/c exit')
            foreach ($k in $keyNames) { if ($psi.EnvironmentVariables.ContainsKey($k)) { $psi.EnvironmentVariables.Remove($k) } }
            foreach ($k in $Window.Keys) { $psi.EnvironmentVariables[$k] = $Window[$k] }
            Set-ShaderKeyEnv $psi $keyFile $keyDir -Ram16:$Mode16 -GpuName $Card
            (@($keyNames | Where-Object { $psi.EnvironmentVariables.ContainsKey($_) } | ForEach-Object { "$_=$($psi.EnvironmentVariables[$_])" }) -join ' ')
        }
        $keyBad = @(
            @('nothing saved', 'VICTORY_NAN_SCRUB=1', (& $keyEnv '')),
            @('the window has it off', 'VICTORY_NAN_SCRUB=1', (& $keyEnv '' $false 'NVIDIA GeForce RTX 5060' @{ VICTORY_NAN_SCRUB = '0' })),
            @('off in the file', 'VICTORY_NAN_SCRUB=0', (& $keyEnv "VICTORY_NAN_SCRUB=0`r`n")),
            @('empty in the file', '', (& $keyEnv "VICTORY_NAN_SCRUB=`r`n" $false 'NVIDIA GeForce RTX 5060' @{ VICTORY_NAN_SCRUB = '1' })),
            @('16 GB profile', 'VICTORY_NAN_SCRUB=1 XIAOHU_HW_RT_DEFAULT=0', (& $keyEnv '' $true)),
            @('16 GB profile, ray tracing chosen', 'VICTORY_NAN_SCRUB=1 VICTORY_HW_RT=1', (& $keyEnv "VICTORY_HW_RT=1`r`n" $true)),
            @('16 GB profile, row put back', 'VICTORY_NAN_SCRUB=1 XIAOHU_HW_RT_DEFAULT=0', (& $keyEnv "VICTORY_HW_RT=`r`n" $true)),
            @('16 GB profile, default named', 'VICTORY_NAN_SCRUB=1 XIAOHU_HW_RT_DEFAULT=1', (& $keyEnv '' $true 'NVIDIA GeForce RTX 5060' @{ XIAOHU_HW_RT_DEFAULT = '1' })),
            @('AMD card', 'VICTORY_NAN_SCRUB=1 VICTORY_LEAVE_OUT=cad3ecfdcdcf2a7d', (& $keyEnv '' $false 'AMD Radeon RX 7800 XT')),
            @('AMD card, a hash of the player', 'VICTORY_NAN_SCRUB=1 VICTORY_LEAVE_OUT=1111222233334444,cad3ecfdcdcf2a7d', (& $keyEnv "VICTORY_LEAVE_OUT=1111222233334444`r`n" $false 'AMD Radeon RX 7800 XT')),
            @('AMD card, glass kept', 'VICTORY_NAN_SCRUB=1 VICTORY_AMD_GLASS_PREPASS=1', (& $keyEnv "VICTORY_AMD_GLASS_PREPASS=1`r`n" $false 'AMD Radeon RX 7800 XT'))
        ) | Where-Object { $_[1] -cne $_[2] } | ForEach-Object { "$($_[0]): '$($_[2])' instead of '$($_[1])'" }
        & $check (@($keyBad).Count -eq 0) "shader builds and the status check name the shaders as the game does$(if ($keyBad) { ': ' + ($keyBad -join '; ') })"
        # The game's side of the same rule: were its value to change, the window would have to follow.
        $pfRaw = [IO.File]::ReadAllText((Join-Path $scripts 'play-foxhound.ps1'))
        & $check ($pfRaw -match "(?m)^\s+VICTORY_NAN_SCRUB = '1'\r?$") 'play-foxhound.ps1 still gives every game VICTORY_NAN_SCRUB=1, as Set-ShaderKeyEnv does'
        $guiRaw = [IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1'))
        $tableRows = New-Object System.Collections.ArrayList
        $tableWrong = @(Test-ShaderNameTable $tmp $tableRows)
        & $check ($tableRows.Count -ge 184 -and $tableWrong.Count -eq 0) "the game, the window, PREPARE-SHADERS.cmd and PLAY_FRAMEGEN.cmd name the same shaders ($($tableRows.Count) starts)$(if ($tableWrong) { ': ' + ($tableWrong -join '; ') })"
        foreach ($bad in @(Test-WindowStart $tmp)) { & $check (-not $bad.Wrong) "$($bad.What)$(if ($bad.Wrong) { ": $($bad.Wrong)" })" }
        $keptThere = if ($pfRaw -match '(?m)^\$paths = (.+?)\r?$') { $Matches[1] } else { '' }
        & $check ($keptThere -ceq "'$($VictoryNamesKept -join "', '")'") 'the window clears the same VICTORY_ names as play-foxhound.ps1'
        & $check (@([regex]::Matches($guiRaw, '(?m)^    Set-OverlayShaderEnv \$psi \$settingsPath\r?$')).Count -eq 2) 'both shader builds of the window go through Set-ShaderKeyEnv'
        & $check ((Get-PlayCommand '16' -Preload).Arguments -like '*PLAY_FRAMEGEN.cmd" preload 16"' -and (Get-PlayCommand '3' -Preload).Arguments -like '*PLAY_FRAMEGEN.cmd" preload 3"') 'Preload Shaders passes the 16 GB profile on (preload 16)'

        # 8. Play commands, render scale persistence, paste validation, stray merge, reset backup, game_dir.txt.
        $c3 = Get-PlayCommand '3'; $c16 = Get-PlayCommand '16'
        $autoNine = Get-AutoProfileMode 32768 'AMD Radeon RX 9070 XT' 16304 8
        & $check ($autoNine -eq '9' -and (Get-RecommendedWhy $autoNine '32 GB') -like 'This card has 16 GB*' -and (Get-RecommendedWhy '16' '15.9 GB') -like 'Windows sees 15.9 GB of RAM.*' -and (Get-RecommendedWhy '3' '32 GB') -like 'Mode 3 *') "the reason for a mode fits the card: $(Get-RecommendedWhy $autoNine '32 GB')"
        & $check ((Get-RecommendedMode 16282) -eq '16' -and (Get-RecommendedMode 20479) -eq '16' -and (Get-RecommendedMode 20480) -eq '3' -and (Get-RecommendedMode 0) -eq '3') 'physical RAM below 20 GiB recommends the 16 GB mode independently of commit'
        & $check ((Get-AutoProfileMode 32768 'GeForce GTX 1660 Ti' 0 8) -eq '7' -and (Get-AutoProfileMode 32768 'Radeon' 8192 8) -eq '7') 'GTX 16 and small dedicated memory recommend the low-spec profile'
        & $check ((Get-AutoProfileMode 32768 'GeForce RTX 4090' 24576 6) -eq '3' -and (Get-AutoProfileMode 32768 'GeForce RTX 4090' 24576 8) -eq '9' -and (Get-AutoProfileMode 16384 'GeForce RTX 4090' 24576 8) -eq '16') 'Series X 1080p recommendation respects physical core count and the RAM profile'
        & $check ((Get-AutoProfileMode 32768 'AMD Radeon RX 9060 XT' 16191 8) -eq '9' -and (Get-AutoProfileMode 32768 'AMD Radeon RX 9070' 16191 8) -eq '9' -and (Get-AutoProfileMode 32768 'AMD Radeon RX 9060 XT' 8151 8) -eq '7' -and (Get-AutoProfileMode 32768 'AMD Radeon RX 9070' 16191 6) -eq '3' -and (Get-AutoProfileMode 32768 'AMD Radeon RX 6700 XT' 12226 8) -eq '3') 'RX 9060 and 9070 with 16 GB recommend Series X 1080p as RTX cards do'
        $fsrYes = 'AMD Radeon RX 6600', 'AMD Radeon RX 6700 XT', 'AMD Radeon RX 7800 XT', 'AMD Radeon RX 7900 GRE', 'AMD Radeon RX 9060 XT', 'AMD Radeon RX 9070', 'AMD Radeon RX 6600M', 'AMD Radeon RX 6700S', 'AMD Radeon RX 6850M XT', 'AMD Radeon RX 7600M XT', 'AMD Radeon RX 7700S', 'AMD Radeon(TM) RX 6600S', 'AMD Radeon RX 9070M XT', 'AMD Radeon PRO W6600', 'AMD Radeon PRO W7800', 'AMD Radeon AI PRO R9700', 'AMD Radeon(TM) 680M', 'AMD Radeon 660M', 'AMD Radeon 780M Graphics', 'AMD Radeon(TM) 890M Graphics', 'AMD Radeon(TM) 8060S Graphics'
        $fsrNo = 'AMD Radeon RX 5700 XT', 'AMD Radeon RX 580', 'AMD Radeon RX Vega', 'AMD Radeon(TM) Graphics', 'AMD Radeon Pro W5700', 'AMD FirePro W7000', 'AMD FirePro W7170M', 'AMD Radeon R9 390', 'AMD Radeon HD 7660D', 'NVIDIA GeForce RTX 4070', 'NVIDIA GeForce GTX 660M', 'NVIDIA RTX PRO 6000', 'Intel(R) Arc(TM) B580 Graphics', ''
        $fsrWrong = @($fsrYes | Where-Object { -not (Test-AmdFsr4Card $_) }) + @($fsrNo | Where-Object { Test-AmdFsr4Card $_ })
        & $check ($fsrWrong.Count -eq 0) "AMD cards from RX 6000 on are known by every name Windows gives them ($($fsrWrong -join '; '))"
        $rdna4 = @($fsrYes | Where-Object { Test-AmdRdna4Card $_ }) -join '|'
        & $check ($rdna4 -eq 'AMD Radeon RX 9060 XT|AMD Radeon RX 9070|AMD Radeon RX 9070M XT|AMD Radeon AI PRO R9700') "FSR 4 frame generation is said of RX 9000 alone ($rdna4)"
        & $check ((Get-SimulatedVramMB '6144') -eq 6144 -and (Get-SimulatedVramMB 'off') -eq 0 -and (Get-SimulatedVramMB '512') -eq 0 -and (Get-EffectiveCardMB 12288 6144) -eq 6144 -and (Get-EffectiveCardMB 6144 12288) -eq 6144 -and (Get-AutoProfileMode 32768 'NVIDIA GeForce RTX 4070' (Get-EffectiveCardMB 12288 (Get-SimulatedVramMB '6144')) 8) -eq '7') 'simulated VRAM cap lowers launcher card size and switches auto-profile to low-spec mode'
        & $check ((-not (Test-SavedModeChoice @{mode='3'})) -and (Test-SavedModeChoice @{mode='3'; mode_chosen='1'}) -and (Test-SavedModeChoice @{mode='2'})) 'a shipped mode=3 permits hardware selection and explicit choices persist'
        $modeDir = Join-Path $tmp 'mode-choice'
        New-Item -ItemType Directory $modeDir | Out-Null
        foreach ($autoMode in @('7', '9')) {
            Save-Mode $modeDir $autoMode $false
            & $check (-not (Test-Path (Join-Path $modeDir $IniName))) "playing automatic mode $autoMode leaves fresh preferences empty"
        }
        Write-LauncherIni $modeDir @{ mode = '2'; language = 'en' }
        Save-Mode $modeDir '9' $false
        $saved = Read-LauncherIni $modeDir
        & $check ($saved.mode -eq '2' -and (Test-SavedModeChoice $saved)) 'automatic mode preserves a legacy choice'
        Save-Mode $modeDir '9' $true
        $saved = Read-LauncherIni $modeDir
        & $check ($saved.mode -eq '9' -and $saved.mode_chosen -eq '1' -and $saved.language -eq 'en' -and (Test-SavedModeChoice $saved)) 'explicitly picking the recommendation persists it and preserves unrelated settings'
        $c3Med = Get-PlayCommand '3' -RenderScale 'medium'
        $c3High = Get-PlayCommand '3' -RenderScale 'high'
        $c16High = Get-PlayCommand '16' -RenderScale 'high'
        $cBad = Get-PlayCommand '1' -RenderScale 'ultra'
        & $check ($c3.Arguments -ceq "/c `"`"$(Join-Path $repo 'PLAY_FRAMEGEN.cmd')`" 3`"" -and $c16.Arguments -ceq "/c `"`"$(Join-Path $repo 'PLAY_16GB.cmd')`"`"") 'Get-PlayCommand produces expected PLAY_FRAMEGEN.cmd / PLAY_16GB.cmd commands'
        & $check ($c3.RenderScale -eq 'medium' -and $c3.ScaleValue -eq '0.58' -and $c3.Env['GTA6_RENDER_SCALE'] -eq '0.58') 'Get-PlayCommand defaults render scale to Medium (0.58)'
        & $check ($c3Med.ScaleValue -eq '0.58' -and $c3Med.Env['GTA6_RENDER_SCALE'] -eq '0.58' -and $c3High.RenderScale -eq 'high' -and $c3High.ScaleValue -eq '0.75' -and $c3High.Env['GTA6_RENDER_SCALE'] -eq '0.75' -and $c16High.Env['GTA6_RENDER_SCALE'] -eq '0.75') 'Get-PlayCommand hands GTA6_RENDER_SCALE=0.58 for Medium and 0.75 for High'
        & $check ($cBad.RenderScale -eq 'medium' -and $cBad.ScaleValue -eq '0.58' -and $cBad.Env['GTA6_RENDER_SCALE'] -eq '0.58') 'Get-PlayCommand falls back to Medium (0.58) for unknown render scale'
        & $check ($c3.Env['XIAOHU_LAUNCHED_BY'] -eq 'xiaohu-launcher' -and $c16.Env['XIAOHU_LAUNCHED_BY'] -eq 'xiaohu-launcher') 'Get-PlayCommand passes XIAOHU_LAUNCHED_BY=xiaohu-launcher launch token'

        $rsIniDir = Join-Path $tmp 'render-scale-ini'
        New-Item -ItemType Directory -Force $rsIniDir | Out-Null
        & $check ((Get-SavedRenderScale $rsIniDir) -eq 'medium') 'render_scale defaults to medium when launcher.ini is absent'
        Write-LauncherIni $rsIniDir @{ mode = '1' }
        & $check ((Get-SavedRenderScale $rsIniDir) -eq 'medium') 'render_scale defaults to medium when key is missing from launcher.ini'
        $null = Set-SavedRenderScale $rsIniDir 'high'
        $rsIniHigh = Read-LauncherIni $rsIniDir
        & $check ((Get-SavedRenderScale $rsIniDir) -eq 'high' -and $rsIniHigh['render_scale'] -eq 'high' -and $rsIniHigh['mode'] -eq '1') 'render_scale=high saves and reads back from launcher.ini while preserving mode'
        $null = Set-SavedRenderScale $rsIniDir 'medium'
        $rsIniMed = Read-LauncherIni $rsIniDir
        & $check ((Get-SavedRenderScale $rsIniDir) -eq 'medium' -and $rsIniMed['render_scale'] -eq 'medium' -and $rsIniMed['mode'] -eq '1') 'render_scale=medium saves and reads back from launcher.ini while preserving mode'
        Write-LauncherIni $rsIniDir @{ mode = '2'; render_scale = 'ultra' }
        & $check ((Get-SavedRenderScale $rsIniDir) -eq 'medium') 'unknown saved render_scale value in launcher.ini falls back to medium'
        $atomicDir = Join-Path $tmp 'atomic-ini-lock'
        New-Item -ItemType Directory -Force $atomicDir | Out-Null
        Write-LauncherIni $atomicDir @{ mode = '7'; render_scale = 'high' }
        $lockedIni = Join-Path $atomicDir $IniName
        $lockStream = [IO.File]::Open($lockedIni, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
        $lockThrew = $false
        try { Write-LauncherIni $atomicDir @{ mode = '1' } } catch { $lockThrew = $true } finally { $lockStream.Dispose() }
        $afterLock = Read-LauncherIni $atomicDir
        $leftoverTmp = @(Get-ChildItem -LiteralPath $atomicDir -Filter '*.tmp' -ErrorAction SilentlyContinue).Count
        & $check ($lockThrew -and $afterLock['mode'] -eq '7' -and $afterLock['render_scale'] -eq 'high' -and $leftoverTmp -eq 0) 'Write-LauncherIni preserves existing file and cleans temp when locked'
        [IO.File]::WriteAllBytes($lockedIni, [byte[]]@())
        & $check ((Read-LauncherIni $atomicDir).Count -eq 0 -and (Get-SavedRenderScale $atomicDir) -eq 'medium') 'empty launcher.ini falls back cleanly to defaults'

        $c3FcOn = Get-PlayCommand '3' -FlipCover 'on'
        $c3FcOff = Get-PlayCommand '3' -FlipCover 'off'
        $c16FcOff = Get-PlayCommand '16' -FlipCover 'off'
        & $check ($c3.FlipCover -eq 'on' -and (-not $c3.Env.ContainsKey('XIAOHU_FLIP_COVER')) -and $c3FcOn.FlipCover -eq 'on' -and (-not $c3FcOn.Env.ContainsKey('XIAOHU_FLIP_COVER'))) 'Get-PlayCommand defaults flip cover to on (leaves XIAOHU_FLIP_COVER unset)'
        & $check ($c3FcOff.FlipCover -eq 'off' -and $c3FcOff.Env['XIAOHU_FLIP_COVER'] -eq '0' -and $c16FcOff.Env['XIAOHU_FLIP_COVER'] -eq '0') 'Get-PlayCommand passes XIAOHU_FLIP_COVER=0 when flip cover is unticked'
        $fcIniDir = Join-Path $tmp 'flip-cover-ini'
        New-Item -ItemType Directory -Force $fcIniDir | Out-Null
        & $check ((Get-SavedFlipCover $fcIniDir) -eq 'on') 'flip_cover defaults to on when launcher.ini is absent'
        Write-LauncherIni $fcIniDir @{ mode = '3'; render_scale = 'high' }
        & $check ((Get-SavedFlipCover $fcIniDir) -eq 'on') 'flip_cover defaults to on when key is missing from launcher.ini'
        $null = Set-SavedFlipCover $fcIniDir 'off'
        $fcIniOff = Read-LauncherIni $fcIniDir
        & $check ((Get-SavedFlipCover $fcIniDir) -eq 'off' -and $fcIniOff['flip_cover'] -eq 'off' -and $fcIniOff['mode'] -eq '3' -and $fcIniOff['render_scale'] -eq 'high') 'flip_cover=off saves and reads back while preserving mode and render_scale'
        $null = Set-SavedFlipCover $fcIniDir 'on'
        & $check ((Get-SavedFlipCover $fcIniDir) -eq 'on') 'flip_cover=on saves and reads back from launcher.ini'
        Write-LauncherIni $fcIniDir @{ mode = '3'; flip_cover = 'maybe' }
        & $check ((Get-SavedFlipCover $fcIniDir) -eq 'on') 'unknown saved flip_cover value in launcher.ini falls back to on'
        & $check ((Resolve-FlipCoverChoice '') -and (Resolve-FlipCoverChoice '1') -and (-not (Resolve-FlipCoverChoice '0')) -and (-not (Resolve-FlipCoverChoice 'off'))) 'launch-checks Resolve-FlipCoverChoice defaults true and maps 0/off to false'
        $paste = ConvertFrom-PastedLines "VICTORY_A=1`r`nXIAOHU_HDR=1`r`n# comment`r`nBAD_LINE"
        & $check ($paste.Good.Count -eq 2 -and $paste.Bad.Count -eq 1 -and $paste.Skipped -eq 1) 'ConvertFrom-PastedLines parses VICTORY_* and XIAOHU_* lines and skips comments'
        $backup = (Reset-SettingsFile $sp).Settings
        & $check ($backup -and (Test-Path -LiteralPath $backup) -and @(Read-SettingsFile $sp | Where-Object Kind -eq 'setting').Count -eq 0) 'Reset-SettingsFile backs up before clearing'
        $rmFile = Join-Path $tmp 'remove-choice.txt'
        [IO.File]::WriteAllText($rmFile, "VICTORY_HW_RT=1`r`nVICTORY_MENU_FRAMEGEN=0`r`nXIAOHU_NOT_IN_THE_MENU=1`r`n")
        $rmEntries = Read-SettingsFile $rmFile
        $rmKeysBefore = $script:ManagedKeys
        $script:ManagedKeys = $model0.ManagedKeys   # as the window has them once it knows the menu
        $rmHow = @(foreach ($rmName in 'VICTORY_HW_RT', 'VICTORY_MENU_FRAMEGEN', 'XIAOHU_NOT_IN_THE_MENU', 'VICTORY_ANISO_16_NONE') { Remove-SettingChoice $rmEntries '' $rmName }) -join ' '
        $script:ManagedKeys = $rmKeysBefore
        $rmLeft = @($rmEntries | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join ' '
        & $check ($rmHow -ceq 'emptied removed removed missing' -and $rmLeft -ceq 'VICTORY_HW_RT=') "removing a line of an F1 row leaves it empty, any other goes (got '$rmHow', left '$rmLeft')"
        # The F1 menu's choices lie in settings.ini as well. Reset puts both back and leaves a file without lines, so that
        # an old victory-settings.txt under LOCALAPPDATA stays out; also where this folder had none.
        $rsDir = Join-Path $tmp 'reset-all'
        $rsData = Join-Path $rsDir 'data'
        $rsIni = Join-Path $rsData '7952987A\settings.ini'
        New-Item -ItemType Directory -Force (Split-Path -Parent $rsIni) | Out-Null
        New-Item -ItemType Directory -Force (Join-Path $rsData 'save-backups') | Out-Null
        [IO.File]::WriteAllText((Join-Path $rsData 'save-backups\settings.ini'), "hdr = on`n")
        $rsText = "; mine`n[picture]`nframe_rate = 30 ; for the TV`nmotion_blur = default`nray_tracing = off`n`n[xiaohu]`nload_tip = keep`nray_tracing = on`nperformance_preset = on`nperformance_preset_backup = 1`nperformance_preset_backup_lod = 2`npad_left_dead = 10`n`n[controller] ; mine`n; for the left hand`nbind_a = x`n; the layer`n[layer] # of the program`npipeline_cache_dir = `"D:\My #1 games\pipelines`"`npreload_threads = low`n"
        [IO.File]::WriteAllText($rsIni, $rsText)
        $rsPath = Join-Path $rsDir $SettingsName
        $rsDone = Reset-SettingsFile $rsPath $rsData
        $rsWant = @('; mine', '[picture]', 'frame_rate = default ; for the TV', 'motion_blur = default', 'ray_tracing = default', '', '[xiaohu]', 'pad_left_dead = 10', '', '[controller] ; mine', '; for the left hand', 'bind_a = x', '; the layer', '[layer] # of the program', 'pipeline_cache_dir = "D:\My #1 games\pipelines"', 'preload_threads = low', '') -join "`r`n"
        $rsGot = [IO.File]::ReadAllText($rsIni)
        & $check ($rsGot -ceq $rsWant) "reset puts settings.ini to its defaults and keeps [layer], the buttons, dead zones and comments$(if ($rsGot -cne $rsWant) { ": $rsGot" })"
        & $check ($rsDone.Settings -eq '' -and @($rsDone.Ini).Count -eq 1 -and [IO.File]::ReadAllText($rsDone.Ini[0]) -ceq $rsText -and [IO.File]::ReadAllText((Join-Path $rsData 'save-backups\settings.ini')) -ceq "hdr = on`n") 'reset copies settings.ini first and touches the title folders only'
        & $check ([IO.File]::ReadAllText($rsPath) -ceq "$DefaultSettingsHeader`r`n") 'reset leaves victory-settings.txt with its first line alone, also where there was none'
        # What the player made by hand stays, as it counted: the controller, folders (the saves lie in one) and comments.
        $rsKeep = "# my notes`r`nVICTORY_HW_RT=1`r`nXIAOHU_DATA_DIR=E:\one`r`nXIAOHU_DATA_DIR=D:\my saves`r`nXIAOHU_CONTROLS_INI=D:\keys.ini`r`nXIAOHU_PAD_BIND_A=pad:b`r`nXIAOHU_PAD_BIND_B=`r`nVICTORY_PAD_LEFT_DEADZONE=10`r`nXIAOHU_STABLE_PATH=1`r`nXIAOHU_CACHE_DIR=E:\gone`r`nXIAOHU_CACHE_DIR=`r`nVICTORY_MENU_FILE_X=1`r`n"
        $rsMine = "$DefaultSettingsHeader`r`n# my notes`r`nXIAOHU_DATA_DIR=D:\my saves`r`nXIAOHU_CONTROLS_INI=D:\keys.ini`r`nXIAOHU_PAD_BIND_A=pad:b`r`nXIAOHU_PAD_BIND_B=`r`nVICTORY_PAD_LEFT_DEADZONE=10`r`n"
        [IO.File]::WriteAllText($rsPath, $rsKeep)
        $null = Reset-SettingsFile $rsPath $rsData
        $rsGot = [IO.File]::ReadAllText($rsPath)
        & $check ($rsGot -ceq $rsMine -and (Get-GameDataDir (Read-VictorySettingsMap $rsPath) $rsDir) -eq 'D:\my saves') "reset keeps the controller's lines, the player's folders and comments: the saves are found where they were$(if ($rsGot -cne $rsMine) { ": $rsGot" })"
        # Without a file here the game took an old one. Its folder of the saves did not count (the launcher names it).
        $rsOld = Join-Path $rsDir 'old.txt'
        [IO.File]::WriteAllText($rsOld, $rsKeep)
        Remove-Item -LiteralPath $rsPath
        $null = Reset-SettingsFile $rsPath $rsData $rsOld
        $rsGot = [IO.File]::ReadAllText($rsPath)
        & $check ($rsGot -ceq "$DefaultSettingsHeader`r`nXIAOHU_PAD_BIND_A=pad:b`r`nXIAOHU_PAD_BIND_B=`r`nVICTORY_PAD_LEFT_DEADZONE=10`r`n") "reset without a file in the folder takes the controller over from the old one, and no folder"
        $rsTold = @(foreach ($tag in $SupportedLocales) {
                $own = ([IO.File]::ReadAllText((Join-Path $repo "locales\$tag.json"), [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
                foreach ($k in 'launcher.reset.title', 'launcher.reset.ask', 'launcher.reset.about', 'menu.reset.about', 'menu.reset.confirm', 'menu.reset.done') { if (-not $own.$k) { "${tag}:$k" } }
            })
        & $check ($rsTold.Count -eq 0) "what a reset takes and leaves is said in $($SupportedLocales.Count) languages$(if ($rsTold) { ": missing $($rsTold -join ', ')" })"
        & $check (@('title', 'ask', 'about' | Where-Object { $ResetEnglish[$_] -cne $locEn.Messages["launcher.reset.$_"] }).Count -eq 0) 'the words of Reset without a language file are those of en.json'
        $prepCases = @(
            @{ Ini = ''; Ram = 16282; Want = $true }, @{ Ini = ''; Ram = 20480; Want = $false }, @{ Ini = ''; Ram = 0; Want = $false }
            @{ Ini = 'mode=9'; Ram = 16282; Want = $false }, @{ Ini = 'mode=16'; Ram = 32600; Want = $true }, @{ Ini = 'mode=3'; Ram = 16282; Want = $true }
        )
        $prepBad = @(foreach ($c in $prepCases) {
                [IO.File]::WriteAllText((Join-Path $rsDir $IniName), $c.Ini)
                if ((Resolve-PrepareProfile $rsDir $c.Ram).Ram16 -ne $c.Want) { "'$($c.Ini)' with $($c.Ram) MB" }
            })
        & $check ($prepBad.Count -eq 0 -and (Resolve-PrepareProfile $rsDir 32600 $true).Ram16 -and -not (Resolve-PrepareProfile $rsDir 16282 $false $true).Ram16) "shaders are prepared for the start the launcher makes, or the one named$(if ($prepBad) { ": wrong for $($prepBad -join ', ')" })"
        $rsNo = $false
        try { $null = Reset-SettingsFile (Join-Path $rsDir 'other.txt') $rsData } catch { $rsNo = $true }
        & $check $rsNo 'reset refuses any other file name'
        $fake = Join-Path $tmp 'Fake Game [Test]'
        New-Item -ItemType Directory -Force $fake | Out-Null
        foreach ($f in 'game_scarlett_master.exe', 'shaders.rpf') { [IO.File]::WriteAllText((Join-Path $fake $f), '') }
        $savedGd = Save-GameDir $tmp $fake
        & $check ($savedGd -eq $fake -and (Test-Path -LiteralPath (Join-Path $tmp 'game_dir.txt'))) 'Save-GameDir validates and writes game_dir.txt'

        # 9. play-foxhound.ps1 parity: ASCII/AST, accepts every upscaler_mode value including ultraperformance,
        #    and respects explicit VICTORY_REFLEX over its default VICTORY_REFLEX_BOOST=1 without changing default.
        $pfPath = Join-Path $scripts 'play-foxhound.ps1'
        $pfBytes = [IO.File]::ReadAllBytes($pfPath)
        $pfNonAscii = $pfBytes | Where-Object { $_ -gt 127 } | Select-Object -First 1
        & $check ($null -eq $pfNonAscii) 'play-foxhound.ps1 is ASCII only'
        $pfTokens = $null; $pfErrs = $null
        $pfAst = [System.Management.Automation.Language.Parser]::ParseFile($pfPath, [ref]$pfTokens, [ref]$pfErrs)
        & $check ($pfErrs.Count -eq 0) "play-foxhound.ps1 parses cleanly via PowerShell AST ($($pfErrs.Count) errors)"
        $dlssParam = $pfAst.ParamBlock.Parameters | Where-Object { $_.Name.VariablePath.UserPath -eq 'Dlss' } | Select-Object -First 1
        $dlssSet = @()
        if ($dlssParam) {
            foreach ($attr in $dlssParam.Attributes) {
                if ($attr.TypeName.Name -eq 'ValidateSet') {
                    foreach ($arg in $attr.PositionalArguments) {
                        if ($arg -is [System.Management.Automation.Language.StringConstantExpressionAst]) {
                            $dlssSet += $arg.Value
                        }
                    }
                }
            }
        }
        $schemaUpscalerModes = @()
        $upSpec = $schema.settings | Where-Object { $_.id -eq 'upscaler_mode' } | Select-Object -First 1
        if ($upSpec) {
            foreach ($v in $upSpec.values) {
                if ($v.value) { $schemaUpscalerModes += [string]$v.value }
            }
        }
        $missingDlss = @($schemaUpscalerModes | Where-Object { $dlssSet -notcontains $_ })
        & $check ($dlssSet -contains 'ultraperformance' -and $missingDlss.Count -eq 0) "play-foxhound.ps1 -Dlss ValidateSet accepts every F1 upscaler_mode value ($($schemaUpscalerModes -join ', '))"

        # Load play-foxhound.ps1 helper functions up to `# End of Format-RestartArgs.` in a child scope and test them.
        $pfLines = [IO.File]::ReadAllLines($pfPath)
        $endIdx = -1
        for ($li = 0; $li -lt $pfLines.Count; $li++) {
            if ($pfLines[$li] -match '^#\s*End of Format-RestartArgs\.') { $endIdx = $li; break }
        }
        $fnStartIdx = -1
        for ($li = 0; $li -lt $endIdx; $li++) {
            if ($pfLines[$li] -match '^function\s+') { $fnStartIdx = $li; break }
        }
        if ($fnStartIdx -ge 0 -and $endIdx -gt $fnStartIdx) {
            $helperSrc = ($pfLines[$fnStartIdx..$endIdx]) -join "`r`n"
            $pfTestRes = & {
                Invoke-Expression $helperSrc
                $allOk = $true
                foreach ($mv in $schemaUpscalerModes) {
                    if ((Resolve-MenuDlssMode $mv 'quality') -ne $mv) { $allOk = $false }
                }
                $upAlias = ((Resolve-MenuDlssMode 'ultra performance' 'quality') -eq 'ultraperformance') -and
                    ((Resolve-MenuDlssMode 'ultra quality' 'quality') -eq 'ultraquality') -and
                    ((Resolve-MenuDlssMode 'ultra_quality' 'quality') -eq 'ultraquality') -and
                    ((Resolve-MenuDlssMode 'ultra-quality' 'quality') -eq 'ultraquality') -and
                    ((Resolve-MenuDlssMode 'native' 'quality') -eq 'dlaa')
                $upEmpty = (Resolve-MenuDlssMode '' 'performance') -eq 'performance'

                # Reflex: default keeps VICTORY_REFLEX_BOOST=1; explicit VICTORY_REFLEX=on wins over default boost.
                $sDef = @{ VICTORY_REFLEX_BOOST = '1' }
                $mDef = [ordered]@{}
                Join-Settings $sDef $mDef @{}
                Resolve-ReflexSettings $sDef $mDef @{}
                $defKeepsBoost = ($sDef['VICTORY_REFLEX_BOOST'] -eq '1')

                $sOn = @{ VICTORY_REFLEX_BOOST = '1' }
                $mOn = [ordered]@{ VICTORY_REFLEX = 'on' }
                Join-Settings $sOn $mOn @{}
                Resolve-ReflexSettings $sOn $mOn @{}
                $explicitOnWins = ($sOn['VICTORY_REFLEX'] -eq 'on' -and (-not $sOn.ContainsKey('VICTORY_REFLEX_BOOST')))

                $sBoth = @{ VICTORY_REFLEX_BOOST = '1' }
                $mBoth = [ordered]@{ VICTORY_REFLEX = 'on'; VICTORY_REFLEX_BOOST = '1' }
                Join-Settings $sBoth $mBoth @{}
                Resolve-ReflexSettings $sBoth $mBoth @{}
                $explicitBoostKept = ($sBoth['VICTORY_REFLEX_BOOST'] -eq '1')

                $sModsOff = @{}
                $mModsOff = [ordered]@{ XIAOHU_NO_MODS = '1' }
                Join-Settings $sModsOff $mModsOff @{}
                $noModsSet = ($sModsOff['XIAOHU_NO_MODS'] -eq '1')
                $mModsOn = [ordered]@{ XIAOHU_NO_MODS = '' }
                Join-Settings $sModsOff $mModsOn @{}
                $noModsCleared = (-not $sModsOff.ContainsKey('XIAOHU_NO_MODS'))

                $rsMedVal = Resolve-RenderScaleValue 'medium'
                $rsHighVal = Resolve-RenderScaleValue 'high'
                $rsNumVal = Resolve-RenderScaleValue '0.75'
                $rsBadVal = Resolve-RenderScaleValue 'bogus'
                $sRs0 = @{}; $rRs0 = Set-RenderScaleSetting $sRs0 '0.75' ([ordered]@{}) $false
                $sRsMenu = @{}; $rRsMenu = Set-RenderScaleSetting $sRsMenu '0.75' ([ordered]@{ VICTORY_MENU_DLSS = 'balanced' }) $false
                $sRsOff = @{}; $rRsOff = Set-RenderScaleSetting $sRsOff '0.75' ([ordered]@{}) $true
                $rsRestart = Format-RestartArgs @{ Exe = 'game.exe'; Build = 'release'; Res = '1080'; Dlss = 'quality'; RenderScale = '0.75'; FrameGenX = 2; FgType = 'auto'; Fps = 0 } @{}
                $rsOk = ($rsMedVal -eq '0.58' -and $rsHighVal -eq '0.75' -and $rsNumVal -eq '0.75' -and $rsBadVal -eq '' -and
                    $rRs0 -eq '0.75' -and $sRs0['XIAOHU_UPSCALER_SCALE'] -eq '0.75' -and
                    $rRsMenu -eq '' -and (-not $sRsMenu.ContainsKey('XIAOHU_UPSCALER_SCALE')) -and
                    $rRsOff -eq '' -and (-not $sRsOff.ContainsKey('XIAOHU_UPSCALER_SCALE')) -and
                    $rsRestart -like "*-RenderScale '0.75'*")

                $bomFile = Join-Path $tmp 'pf-bom-settings.txt'
                $bomBytes = [byte[]](0xEF, 0xBB, 0xBF) + [Text.Encoding]::UTF8.GetBytes("XIAOHU_RT_COUNTERS=1`r`nXIAOHU_STREAM_BUDGET=`"2200`"`r`nvictory_ram16_profile=1`r`n")
                [IO.File]::WriteAllBytes($bomFile, $bomBytes)
                $mBom = Read-SettingsMenuFile $bomFile
                $sBom = @{}
                Join-Settings $sBom $mBom @{}
                $bomOk = ($mBom.Contains('XIAOHU_RT_COUNTERS') -and $mBom['XIAOHU_RT_COUNTERS'] -eq '1' -and
                    $mBom.Contains('XIAOHU_STREAM_BUDGET') -and $mBom['XIAOHU_STREAM_BUDGET'] -eq '2200' -and
                    $mBom.Contains('VICTORY_RAM16_PROFILE') -and $mBom['VICTORY_RAM16_PROFILE'] -eq '1' -and
                    $sBom['XIAOHU_RT_COUNTERS'] -eq '1' -and $sBom['XIAOHU_STREAM_BUDGET'] -eq '2200' -and $sBom['VICTORY_RAM16_PROFILE'] -eq '1')

                $u16File = Join-Path $tmp 'pf-utf16-settings.txt'
                $u16Bytes = [byte[]](0xFF, 0xFE) + [Text.Encoding]::Unicode.GetBytes("XIAOHU_RT_COUNTERS=1`r`nXIAOHU_STREAM_BUDGET=2200`r`nVICTORY_RAM16_PROFILE=1`r`n")
                [IO.File]::WriteAllBytes($u16File, $u16Bytes)
                $mU16 = Read-SettingsMenuFile $u16File
                $u16Ok = ($mU16['XIAOHU_RT_COUNTERS'] -eq '1' -and $mU16['XIAOHU_STREAM_BUDGET'] -eq '2200' -and $mU16['VICTORY_RAM16_PROFILE'] -eq '1')

                # Clear-ShadowedXiaohuSettings clears stale XIAOHU_FRAME_INTERVAL_MS/_US and XIAOHU_FRAMEGEN/_X
                # when menu/launcher sets Uncapped/-FixedStep/VICTORY_MENU_FRAMEGEN, while honoring explicit -More.
                $sSh1 = @{ VICTORY_FRAME_INTERVAL_MS = '0'; XIAOHU_FRAME_INTERVAL_MS = '33'; XIAOHU_FRAMEGEN = '1'; XIAOHU_FRAMEGEN_X = '4' }
                Clear-ShadowedXiaohuSettings $sSh1 ([ordered]@{ VICTORY_MENU_FRAMEGEN = '0' }) @{} $false 1000
                $shUncapOk = ((-not $sSh1.ContainsKey('XIAOHU_FRAME_INTERVAL_MS')) -and (-not $sSh1.ContainsKey('XIAOHU_FRAMEGEN')) -and (-not $sSh1.ContainsKey('XIAOHU_FRAMEGEN_X')) -and ($sSh1['VICTORY_FRAME_INTERVAL_MS'] -eq '0'))

                $sSh2 = @{ VICTORY_FRAME_INTERVAL_US = '16667'; XIAOHU_FRAME_INTERVAL_US = '33333' }
                Clear-ShadowedXiaohuSettings $sSh2 ([ordered]@{}) @{} $true 60
                $shFixedOk = ((-not $sSh2.ContainsKey('XIAOHU_FRAME_INTERVAL_US')) -and ($sSh2['VICTORY_FRAME_INTERVAL_US'] -eq '16667'))

                $sSh3 = @{ VICTORY_FRAME_INTERVAL_MS = '0'; XIAOHU_FRAME_INTERVAL_MS = '25' }
                Clear-ShadowedXiaohuSettings $sSh3 ([ordered]@{}) @{ XIAOHU_FRAME_INTERVAL_MS = '25' } $false 1000
                $shMoreOk = ($sSh3['XIAOHU_FRAME_INTERVAL_MS'] -eq '25')

                # Merge-AmdGlassLeaveOut merges cad3ecfdcdcf2a7d into VICTORY_LEAVE_OUT and also XIAOHU_LEAVE_OUT
                # when XIAOHU_LEAVE_OUT is set, and respects XIAOHU_AMD_GLASS_PREPASS=1 opt-out.
                $sAmd1 = @{}
                Merge-AmdGlassLeaveOut $sAmd1 $true '' '' ''
                $sAmd2 = @{ XIAOHU_LEAVE_OUT = 'abcdef0123456789' }
                Merge-AmdGlassLeaveOut $sAmd2 $true '' '' ''
                $sAmd3 = @{}
                Merge-AmdGlassLeaveOut $sAmd3 $true '1111222233334444' '' ''
                $sAmdOptOut = @{}
                Merge-AmdGlassLeaveOut $sAmdOptOut $true '' '1' ''
                $amdLeaveOk = (($sAmd1['VICTORY_LEAVE_OUT'] -eq 'cad3ecfdcdcf2a7d') -and (-not $sAmd1.ContainsKey('XIAOHU_LEAVE_OUT')) -and
                    ($sAmd2['XIAOHU_LEAVE_OUT'] -eq 'abcdef0123456789,cad3ecfdcdcf2a7d') -and
                    ($sAmd3['XIAOHU_LEAVE_OUT'] -eq '1111222233334444,cad3ecfdcdcf2a7d') -and
                    (-not $sAmdOptOut.ContainsKey('VICTORY_LEAVE_OUT')))

                # Worker counts: ours, or the player's whichever of the names it carries.
                $wkRun = {
                    param([hashtable]$Saved, [bool]$Few, [hashtable]$FromMore = @{})
                    $st = @{ VICTORY_PIPELINE_WORKERS = '4' }
                    $sv = [ordered]@{}; foreach ($k in $Saved.Keys) { $sv[$k] = $Saved[$k] }
                    Join-Settings $st $sv $FromMore
                    Set-WorkerSettings $st $sv $FromMore $Few
                    "$($st['VICTORY_PIPELINE_WORKERS'])/$($st['XIAOHU_PRELOAD_THREADS'])$($st['VICTORY_PRELOAD_THREADS'])/$($st['XIAOHU_WORKERS_BY_LAUNCHER'])"
                }
                $wkNames = 'XIAOHU_PIPELINE_WORKERS', 'VICTORY_PIPELINE_WORKERS', 'XIAOHU_PRELOAD_THREADS', 'VICTORY_PRELOAD_THREADS', 'XIAOHU_PRELOAD_CPU', 'VICTORY_PRELOAD_CPU', 'XIAOHU_WORKERS_BY_LAUNCHER', 'XIAOHU_START_FILLED', 'XIAOHU_TWO_TIER', 'VICTORY_TWO_TIER', 'XIAOHU_COMMON_PIPELINES', 'VICTORY_COMMON_PIPELINES'
                $wkOld = @{}; foreach ($k in $wkNames) { $wkOld[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $null) }
                try {
                    $workersBad = @(
                        @('nothing named, few', '4/4/1', (& $wkRun @{} $true)),
                        @('nothing named, many', '4//1', (& $wkRun @{} $false)),
                        @('threads named', '/6/0', (& $wkRun @{ XIAOHU_PRELOAD_THREADS = '6' } $true)),
                        @('threads named the old way', '/6/0', (& $wkRun @{ VICTORY_PRELOAD_THREADS = '6' } $true)),
                        @('workers named', '7/7/0', (& $wkRun @{ VICTORY_PIPELINE_WORKERS = '7' } $true)),
                        @('threads from -More', '/6/0', (& $wkRun @{} $true @{ XIAOHU_PRELOAD_THREADS = '6' }))
                    ) | Where-Object { $_[1] -cne $_[2] } | ForEach-Object { "$($_[0]): '$($_[2])' instead of '$($_[1])'" }
                    $env:XIAOHU_TWO_TIER = '1'
                    Set-StartFilled @{ VICTORY_TWO_TIER = '0'; XIAOHU_TWO_TIER = '0' }
                    $fillOk = $env:XIAOHU_TWO_TIER -eq '1' -and $env:VICTORY_TWO_TIER -eq '0' -and $env:XIAOHU_START_FILLED -ceq 'VICTORY_TWO_TIER'
                    Set-StartFilled @{ VICTORY_COMMON_PIPELINES = 'off'; XIAOHU_COMMON_PIPELINES = 'off' }
                    $fillOk = $fillOk -and $env:XIAOHU_START_FILLED -ceq 'VICTORY_TWO_TIER VICTORY_COMMON_PIPELINES XIAOHU_COMMON_PIPELINES'
                } finally { foreach ($k in $wkNames) { [Environment]::SetEnvironmentVariable($k, $wkOld[$k]) } }

                # Frame generation named in the environment: victory.exe's own words, and what is none of them.
                $fgWord = { param($r, $k) $n = Read-NamedFrameGen $r $k; "$(if ($null -eq $n.Rate) { '-' } else { $n.Rate })/$($n.Kind)/$(@($n.Unknown).Count)" }
                $fgNamedOk = (& $fgWord '' '') -ceq '-//0' -and (& $fgWord 'off' '') -ceq '0//0' -and (& $fgWord '0' 'auto') -ceq '0//0' -and (& $fgWord ' 2X ' 'FSR4') -ceq '2/fsr/0' -and
                    (& $fgWord 'on' 'dlss') -ceq '2/dlss/0' -and (& $fgWord '6' '3') -ceq '6/mvfg/0' -and (& $fgWord '7x' 'other') -ceq '-//2'

                # The memory profiles give the game only what it reads: these belonged to version 2.
                $memDead = @('TEXTURE_ROOM_PERCENT', 'TEXTURE_KEEP_FREE_MB', 'FRAMEGEN_ROOM_RESERVE', 'FIRST_UPLOAD_UNDER_BUDGET_MB', 'VRAM_TIGHT', 'WINDOWS_UNPOOLED',
                    'WINDOWS_BAR_CEIL_PERCENT', 'RENDER_1080P', 'AMD_SIZE_HANDLE', 'SEND_MOST_MB', 'EXACT_POOL_MB') | Where-Object { @($pfLines | Where-Object { $_ -notmatch '^\s*#' }) -match "VICTORY_$_\b" }
                $barRun = {
                    param([int64]$CardMB, [bool]$Small, [bool]$FgOn)
                    $st = @{}
                    Set-Ram16Settings $st ([ordered]@{ VICTORY_PIPELINE_WORKERS = '4' }) $CardMB $Small $FgOn
                    "$($st.VICTORY_WINDOWS_BAR_MB)/$($st.VICTORY_PIPELINE_WORKERS)/$($st.Count)"
                }
                $smallCard = @{}; Set-SmallCardSettings $smallCard
                $memOk = @($memDead).Count -eq 0 -and $smallCard.Count -eq 1 -and $smallCard.VICTORY_WINDOWS_BAR_MB -eq '0' -and
                    (& $barRun 6144 $true $false) -eq '0/4/2' -and (& $barRun 8188 $true $false) -eq '256/4/2' -and (& $barRun 10053 $false $false) -eq '512/4/2' -and
                    (& $barRun 12010 $false $false) -eq '1536/4/2' -and (& $barRun 16376 $false $false) -eq '2048/4/2' -and (& $barRun 0 $false $false) -eq '512/4/2' -and
                    (& $barRun 16376 $false $true) -eq '0/4/2'

                # --card-budget of the small cards: frame generation's room comes off once, in victory.exe, on cards of 6 to
                # 8.5 GB; every other card, built-in graphics, and the switch off, as in 3.6.
                $cbNames = 'XIAOHU_FG_ROOM_ONCE', 'VICTORY_FG_ROOM_ONCE'
                $cbOld = @{}; foreach ($k in $cbNames) { $cbOld[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $null) }
                try {
                    $cbRow = { param([int64]$CardMB, [bool]$Once) (@('', 'dlss', 'fsr') | ForEach-Object { Get-SmallCardBudgetMB $CardMB $_ $Once }) -join '/' }
                    $budgetBad = @(
                        @('8 GB', '7132/7132/7132', (& $cbRow 8151 $true)),
                        @('6 GB', '5376/5376/5376', (& $cbRow 6144 $true)),
                        @('8 GB, as before', '7132/6620/7004', (& $cbRow 8151 $false)),
                        @('6 GB, as before', '5376/4864/5400', (& $cbRow 6144 $false)),
                        @('4 GB', (& $cbRow 4096 $false), (& $cbRow 4096 $true)),
                        @('9 GB', (& $cbRow 9216 $false), (& $cbRow 9216 $true)),
                        @('unset', 'True', (Test-FgRoomOnce @{} $false)),
                        @('built-in graphics', 'False', (Test-FgRoomOnce @{} $true)),
                        @('off in the settings', 'False', (Test-FgRoomOnce @{ XIAOHU_FG_ROOM_ONCE = ' "Off" ' } $false)),
                        @('its older name', 'False', (Test-FgRoomOnce @{ XIAOHU_FG_ROOM_ONCE = ''; VICTORY_FG_ROOM_ONCE = '0' } $false)),
                        @('built-in graphics, asked for', 'False', (Test-FgRoomOnce @{ XIAOHU_FG_ROOM_ONCE = '1' } $true))
                    ) | Where-Object { "$($_[1])" -cne "$($_[2])" } | ForEach-Object { "$($_[0]): '$($_[2])' instead of '$($_[1])'" }
                    $env:XIAOHU_FG_ROOM_ONCE = 'no'
                    if (Test-FgRoomOnce @{} $false) { $budgetBad = @($budgetBad) + 'the environment is not read' }
                } finally { foreach ($k in $cbNames) { [Environment]::SetEnvironmentVariable($k, $cbOld[$k]) } }

                # A saved count as the PC starts with it. The same rows as the test in apps\xiaohu\src\saved_framegen.rs, but for
                # the last ones: count, generator, FSR's path (no DLSS), MB, Hz; what comes out.
                $timesRows = @(
                    @(3, 'auto', $true, 16128, 144, '3/True/'), @(4, 'auto', $true, 8176, 119, '4/True/'), @(4, 'auto', $true, 6144, 144, '4/True/'),
                    @(4, 'auto', $true, 16128, 100, '3/True/screen'), @(3, 'auto', $true, 16128, 75, '2/False/screen'), @(3, 'auto', $true, 16128, 60, '2/False/screen'),
                    @(3, 'auto', $true, 16128, 0, '2/False/screen'), @(4, 'auto', $true, 4096, 144, '2/False/memory'), @(4, 'auto', $true, 0, 144, '4/True/'),
                    @(2, 'auto', $true, 4096, 60, '2/False/'), @(4, 'mvfg', $true, 8176, 60, '4/False/'), @(4, 'mvfg', $false, 8151, 60, '4/False/'),
                    @(3, 'mvfg', $true, 4096, 144, '2/False/memory'), @(3, 'fsr', $true, 16128, 144, '2/False/fsr'), @(4, 'dlss', $true, 16128, 144, '2/False/fsr'),
                    @(3, 'auto', $false, 8151, 144, '2/False/memory'), @(3, 'dlss', $false, 8151, 144, '2/False/memory'),
                    @(4, 'auto', $false, 12282, 60, '4/False/'), @(4, 'dlss', $false, 12282, 60, '4/False/'),
                    @(0, 'auto', $true, 16128, 60, '0/False/'), @(3, 'dlss', $false, 8151, 144, '3/False/', $true), @(4, 'auto', $true, 4096, 144, '4/True/', $true),
                    @(3, 'auto', $true, 16128, 144, '2/False/fsr', $false, $false), @(4, 'mvfg', $true, 8176, 144, '2/False/memory', $false, $false), @(4, 'mvfg', $false, 12282, 60, '4/False/', $false, $false)
                )
                $timesBad = @(foreach ($r in $timesRows) {
                    $rowHz = $r[4]
                    $fx = Resolve-FrameGenTimes $r[0] $r[1] $r[2] $r[3] ([bool]$r[6]) { $rowHz } $(if ($r.Count -gt 7) { $r[7] } else { $true })
                    $got = "$($fx.Times)/$($fx.ByMvfg)/$($fx.Why)"
                    if ($got -cne $r[5]) { "$($r[0])x $($r[1]), $(if ($r[2]) { 'no DLSS' } else { 'DLSS' }), $($r[3]) MB, $($r[4]) Hz: expected $($r[5]), got $got" }
                })
                $savedXBad = $timesBad + @(@(
                    @('switch, unset', 'False', "$(Test-FgSavedX @{} @{})"),
                    @('switch, on in the settings', 'True', "$(Test-FgSavedX @{ XIAOHU_FG_SAVED_X = ' "On" ' } @{})"),
                    @('switch, its older name', 'True', "$(Test-FgSavedX @{ XIAOHU_FG_SAVED_X = ''; VICTORY_FG_SAVED_X = '1' } $null)"),
                    @('switch, the settings over -More', 'False', "$(Test-FgSavedX @{ XIAOHU_FG_SAVED_X = '0' } @{ XIAOHU_FG_SAVED_X = '1' })")
                ) | Where-Object { $_[1] -cne $_[2] } | ForEach-Object { "$($_[0]): expected $($_[1]), got $($_[2])" })

                # What victory.exe writes is UTF-8, whatever code page the console has; that comes back afterwards.
                $u8File = Join-Path $tmp 'pf-utf8-output.txt'
                $u8Text = -join [char[]](0x041F, 0x0430, 0x043C, 0x044F, 0x0442, 0x044C, 0x20, 0x4E2D, 0x20, 0xFC)
                [IO.File]::WriteAllText($u8File, "$u8Text`r`n", (New-Object Text.UTF8Encoding($false)))
                $u8Before = [Console]::OutputEncoding.CodePage
                $u8Code = 0
                $u8Got = @(Invoke-WithUtf8Output { & $env:ComSpec /c "type `"$u8File`"& exit 5" 2>&1 | ForEach-Object { "$_" } }) -join ''
                $u8Code = $LASTEXITCODE
                $utf8OutOk = ($u8Got.Trim() -ceq $u8Text) -and $u8Code -eq 5 -and [Console]::OutputEncoding.CodePage -eq $u8Before

                # Resolve-UpscalerSettings through the real order (options, Join-Settings, repair): what the start hands to
                # victory.exe for each saved Upscaler choice. Off and a hand-set XIAOHU_UPSCALER must come out untouched.
                $upRun = {
                    param($Base, $Saved, $PcFsr, $Dlss, $EnvUp = '', $IntelXess = $false)
                    $st = @{}; foreach ($k in $Base.Keys) { $st[$k] = $Base[$k] }
                    Join-Settings $st $Saved @{}
                    Resolve-UpscalerSettings $st @{} $PcFsr $Dlss $EnvUp
                    Set-IntelXessDefault $st $IntelXess $Dlss $EnvUp
                    "$($st['XIAOHU_UPSCALER'])/$($st['VICTORY_PC_FSR'])"
                }
                $amdBase = @{ VICTORY_PC_FSR = '1' }
                $nvBase = @{ VICTORY_DLSS = '1' }
                $svDefault = [ordered]@{ VICTORY_UPSCALER = ''; VICTORY_PC_FSR = '' }
                $svDlss = [ordered]@{ VICTORY_UPSCALER = 'dlss'; VICTORY_PC_FSR = '' }
                $svXess = [ordered]@{ VICTORY_UPSCALER = 'xess'; VICTORY_PC_FSR = '' }
                $svFsr = [ordered]@{ VICTORY_UPSCALER = 'fsr'; VICTORY_PC_FSR = '1' }
                $svHand = [ordered]@{ XIAOHU_UPSCALER = 'fsr'; VICTORY_UPSCALER = 'xess' }
                $svHandOff = [ordered]@{ XIAOHU_UPSCALER = 'off'; VICTORY_PC_FSR = '' }
                $upscalerBad = @(
                    @('PC FSR card, nothing saved', '/1', (& $upRun $amdBase ([ordered]@{}) $true 'quality')),
                    @('PC FSR card, Default', '/1', (& $upRun $amdBase $svDefault $true 'quality')),
                    @('PC FSR card, DLSS', '/1', (& $upRun $amdBase $svDlss $true 'quality')),
                    @('PC FSR card, XeSS', 'xess/1', (& $upRun $amdBase $svXess $true 'quality')),
                    @('PC FSR card, FSR', '/1', (& $upRun $amdBase $svFsr $true 'quality')),
                    @('PC FSR card, Off', '/', (& $upRun $amdBase $svDefault $true 'off')),
                    @('PC FSR card, off by hand', 'off/', (& $upRun $amdBase $svHandOff $true 'quality')),
                    @('Intel with libxess.dll, nothing saved', 'xess/1', (& $upRun $amdBase ([ordered]@{}) $true 'quality' '' $true)),
                    @('Intel with libxess.dll, Default', 'xess/1', (& $upRun $amdBase $svDefault $true 'quality' '' $true)),
                    @('Intel with libxess.dll, FSR', '/1', (& $upRun $amdBase $svFsr $true 'quality' '' $true)),
                    @('Intel with libxess.dll, Off', '/', (& $upRun $amdBase $svDefault $true 'off' '' $true)),
                    @('Intel with libxess.dll, off by hand', 'off/', (& $upRun $amdBase $svHandOff $true 'quality' '' $true)),
                    @('Intel with libxess.dll, FSR in the environment', '/1', (& $upRun $amdBase $svDefault $true 'quality' 'fsr' $true)),
                    @('NVIDIA, Default', '/', (& $upRun $nvBase $svDefault $false 'quality')),
                    @('NVIDIA, DLSS', '/', (& $upRun $nvBase $svDlss $false 'quality')),
                    @('NVIDIA, XeSS', 'xess/', (& $upRun $nvBase $svXess $false 'quality')),
                    @('NVIDIA, Off beside an old XeSS line', '/', (& $upRun $nvBase $svXess $false 'off')),
                    @('hand-set line wins', 'fsr/', (& $upRun $nvBase $svHand $false 'quality')),
                    @('hand-set environment wins', '/', (& $upRun $nvBase $svXess $false 'quality' 'fsr'))
                ) | Where-Object { $_[1] -cne $_[2] } | ForEach-Object { "$($_[0]): expected $($_[1]), got $($_[2])" }

                # XeSS chosen without its file is said, and only then.
                $xnDir = Join-Path $tmp 'xess-note'
                New-Item -ItemType Directory -Force (Join-Path $xnDir 'full\xess'), (Join-Path $xnDir 'none') | Out-Null
                [IO.File]::WriteAllText((Join-Path $xnDir 'full\xess\libxess.dll'), 'x')
                $xnFull = Join-Path $xnDir 'full'; $xnNone = Join-Path $xnDir 'none'
                $xessNoteOk = ((Get-XessMissingNote @{ XIAOHU_UPSCALER = 'xess' } '' @($null, '', $xnNone) 'AMD FSR') -like 'XeSS is chosen*AMD FSR upscales instead*Get-Intel-XeSS.cmd*') -and
                    ((Get-XessMissingNote @{ VICTORY_UPSCALER = 'xess' } '' @($xnNone) 'AMD FSR') -ne '') -and
                    ((Get-XessMissingNote @{} 'xess' @($xnNone) 'AMD FSR') -ne '') -and
                    ((Get-XessMissingNote @{ XIAOHU_UPSCALER = 'xess' } '' @($xnNone, $xnFull) 'AMD FSR') -eq '') -and
                    ((Get-XessMissingNote @{ XIAOHU_UPSCALER = 'fsr'; VICTORY_UPSCALER = 'xess' } '' @($xnNone) 'AMD FSR') -eq '') -and
                    ((Get-XessMissingNote @{} '' @($xnNone) 'AMD FSR') -eq '')

                # The last word on the upscaler: as Series S it is never left off (black screen), and what the player named stands.
                # The way there from every saved choice: scripts\tests\saved-choices.ps1.
                $floorRun = { param($Set, $S = $true, $NoDlss = $true, $Instead = 'fsr', $More = @{}, $EnvUp = '') $st = $Set.Clone(); Set-UpscalerFloor $st $More $S $NoDlss $Instead $EnvUp; "$($st['XIAOHU_UPSCALER'])" }
                $savedOff = @{ VICTORY_MENU_DLSS = 'off' }
                $floorBad = @(
                    @('Off saved', 'fsr', (& $floorRun $savedOff)),
                    @('Off saved, Intel with libxess.dll', 'xess', (& $floorRun $savedOff $true $true 'xess')),
                    @('Off saved, Series X', '', (& $floorRun $savedOff $false)),
                    @('off by name', 'fsr', (& $floorRun @{ XIAOHU_UPSCALER = 'off' })),
                    @('RTX without its files', 'fsr', (& $floorRun $savedOff $true $false)),
                    @('DLSS by name without DLSS', 'fsr', (& $floorRun @{ XIAOHU_UPSCALER = 'dlss' } $false)),
                    @('DLSS by name on an RTX', 'dlss', (& $floorRun @{ XIAOHU_UPSCALER = 'dlss' } $true $false)),
                    @('PC FSR is on', '', (& $floorRun @{ VICTORY_PC_FSR = '1' })),
                    @('DLSS is on', '', (& $floorRun @{ VICTORY_DLSS = '1' } $true $false)),
                    @('XeSS by name', 'xess', (& $floorRun @{ XIAOHU_UPSCALER = 'xess' })),
                    @('off with -More', 'off', (& $floorRun @{ XIAOHU_UPSCALER = 'off' } $true $true 'fsr' @{ XIAOHU_UPSCALER = 'off' })),
                    @('named in the environment', '', (& $floorRun $savedOff $true $true 'fsr' @{} 'off'))
                ) | Where-Object { $_[1] -cne $_[2] } | ForEach-Object { "$($_[0]): expected $($_[1]), got $($_[2])" }
                # Frame generation the player chose, from each place, in the game's own order; nothing where only the mode has it.
                $chosenBad = @(
                    @('nobody', '', "$(Get-ChosenFrameGen $null @{} @{} $false)"),
                    @('environment', '0', "$(Get-ChosenFrameGen 0 @{ VICTORY_MENU_FRAMEGEN = '2' } @{} $false)"),
                    @('menu row', '4', "$(Get-ChosenFrameGen $null @{ VICTORY_MENU_FRAMEGEN = '4' } $null $false)"),
                    @('menu row at a 16 GB start', '', "$(Get-ChosenFrameGen $null @{ VICTORY_MENU_FRAMEGEN = '2' } $null $true)"),
                    @('line by hand', '2', "$(Get-ChosenFrameGen $null @{ XIAOHU_FRAME_GENERATION = '2x' } $null $true)"),
                    @('line by hand over the row', '0', "$(Get-ChosenFrameGen $null @{ XIAOHU_FRAME_GENERATION = 'off'; VICTORY_MENU_FRAMEGEN = '2' } $null $false)"),
                    @('a number over the row', '3', "$(Get-ChosenFrameGen $null @{ VICTORY_FRAMEGEN = '3'; VICTORY_MENU_FRAMEGEN = '0' } $null $false)"),
                    @('the row over a plain on', '0', "$(Get-ChosenFrameGen $null @{ VICTORY_FRAMEGEN = '1'; VICTORY_MENU_FRAMEGEN = '0' } $null $false)"),
                    @('-More', '2', "$(Get-ChosenFrameGen $null @{} @{ VICTORY_FRAME_GENERATION = '2x' } $false)")
                ) | Where-Object { $_[1] -cne $_[2] } | ForEach-Object { "$($_[0]): expected $($_[1]), got $($_[2])" }

                @{ SavedXBad = @($savedXBad); FloorBad = @($floorBad); ChosenBad = @($chosenBad); MemOk = $memOk; BudgetBad = @($budgetBad); FgNamedOk = $fgNamedOk; XessNoteOk = $xessNoteOk; AllModes = $allOk; UpAlias = $upAlias; UpEmpty = $upEmpty; DefKeepsBoost = $defKeepsBoost; ExplicitOnWins = $explicitOnWins; ExplicitBoostKept = $explicitBoostKept; NoModsSet = $noModsSet; NoModsCleared = $noModsCleared; RenderScaleOk = $rsOk; BomMenuOk = $bomOk; Utf16MenuOk = $u16Ok; ShadowedOk = ($shUncapOk -and $shFixedOk -and $shMoreOk); AmdLeaveOk = $amdLeaveOk; WorkersBad = @($workersBad); FillOk = $fillOk; Utf8OutOk = $utf8OutOk; UpscalerBad = @($upscalerBad) }
            }
            & $check ($pfTestRes.AllModes -and $pfTestRes.UpAlias -and $pfTestRes.UpEmpty) 'play-foxhound.ps1 Resolve-MenuDlssMode passes through ultraperformance and every F1 upscaler_mode value'
            & $check ($pfTestRes.DefKeepsBoost -and $pfTestRes.ExplicitOnWins -and $pfTestRes.ExplicitBoostKept) 'play-foxhound.ps1 Resolve-ReflexSettings keeps default boost and lets explicit VICTORY_REFLEX win'
            & $check ($pfTestRes.NoModsSet -and $pfTestRes.NoModsCleared) 'play-foxhound.ps1 Join-Settings sets XIAOHU_NO_MODS=1 when off and clears it when empty'
            & $check ($pfTestRes.RenderScaleOk) 'play-foxhound.ps1 RenderScale helpers set XIAOHU_UPSCALER_SCALE for 0.5/0.75, respect victory-settings.txt, and survive F1 restart args'
            & $check ($pfTestRes.BomMenuOk -and $pfTestRes.Utf16MenuOk) 'play-foxhound.ps1 Read-SettingsMenuFile reads UTF-8 BOM line 1, UTF-16LE, quoted values, and lowercase keys into Join-Settings'
            & $check ($pfTestRes.ShadowedOk) 'play-foxhound.ps1 Clear-ShadowedXiaohuSettings clears stale XIAOHU_FRAME_INTERVAL_MS/_US and XIAOHU_FRAMEGEN/_X while respecting -More'
            & $check ($pfTestRes.Utf8OutOk) 'play-foxhound.ps1 reads what victory.exe writes as UTF-8, keeps its exit code and puts the console back'
            & $check ($pfTestRes.WorkersBad.Count -eq 0) "a worker count the player names wins over the launcher's, under each of its names$(if ($pfTestRes.WorkersBad.Count) { ': ' + ($pfTestRes.WorkersBad -join '; ') })"
            & $check ($pfTestRes.FgNamedOk) 'play-foxhound.ps1 Read-NamedFrameGen reads the frame generation a player names in the environment'
            & $check ($pfTestRes.MemOk) 'play-foxhound.ps1 memory profiles (6, 8, 10, 12, 16 GB cards, 16 GB of RAM) set only what the game reads'
            & $check ($pfTestRes.BudgetBad.Count -eq 0) "the card budget of small cards leaves frame generation's room to the game$(if ($pfTestRes.BudgetBad.Count) { ': ' + ($pfTestRes.BudgetBad -join '; ') })"
            & $check (@($pfTestRes.SavedXBad).Count -eq 0) "with XIAOHU_FG_SAVED_X a saved 3x or 4x stays where MVFG makes it, and FSR and small cards with DLSS are held to 2x$(if (@($pfTestRes.SavedXBad).Count) { ': ' + (@($pfTestRes.SavedXBad) -join '; ') })"
            & $check ($pfTestRes.FillOk) 'first-start values are named in XIAOHU_START_FILLED, and one the player set stays'
            & $check ($pfTestRes.AmdLeaveOk) 'play-foxhound.ps1 Merge-AmdGlassLeaveOut merges cad3ecfdcdcf2a7d into XIAOHU_LEAVE_OUT when set and honors XIAOHU_AMD_GLASS_PREPASS=1'
            & $check (@($pfTestRes.UpscalerBad).Count -eq 0) "play-foxhound.ps1 Resolve-UpscalerSettings: Default keeps PC FSR, XeSS sticks, Off and hand-set XIAOHU_UPSCALER untouched $(@($pfTestRes.UpscalerBad) -join '; ')"
            & $check (@($pfTestRes.FloorBad).Count -eq 0) "no saved upscaler choice leaves a Series S start without one (black screen) $(@($pfTestRes.FloorBad) -join '; ')"
            & $check (@($pfTestRes.ChosenBad).Count -eq 0) "frame generation the player chose is found in every place the game reads it from $(@($pfTestRes.ChosenBad) -join '; ')"
            & $check ($pfTestRes.XessNoteOk) 'play-foxhound.ps1 Get-XessMissingNote tells a player who chose XeSS that its file is missing, and nobody else'
        } else {
            & $check $false 'could not locate play-foxhound.ps1 helper block'
        }

        # 9a. Play-path settings merge rule & UTF-16 preservation:
        #     hand-added lines and comments survive every save in order; player's hand-set line wins
        #     over launcher controls unless that control was changed in this session.
        $playKeepDir = Join-Path $tmp 'play-keep'
        New-Item -ItemType Directory -Force $playKeepDir | Out-Null
        $playSp = Join-Path $playKeepDir $SettingsName
        $playSeedLines = @(
            '# hand-added player settings',
            'XIAOHU_RT_COUNTERS=1',
            'XIAOHU_STREAM_BUDGET=2200',
            'VICTORY_RAM16_PROFILE=1',
            'XIAOHU_FLIP_COVER=1',
            'XIAOHU_UPSCALER_SCALE=0.6',
            'CUSTOM_USER_NOTE=keep_me',
            '',
            '; trailing comment'
        )
        $playSeedText = ($playSeedLines -join "`r`n") + "`r`n"
        [IO.File]::WriteAllText($playSp, $playSeedText, (New-Object Text.UTF8Encoding($false)))

        # (a) Untouched launcher controls: file not rewritten; player's lines win over launcher.ini choices.
        $resUntouched = Resolve-LauncherPlayLaunch -SettingsPath $playSp -Mode '3' -RenderScale 'medium' -FlipCover 'off'
        $afterUntouched = [IO.File]::ReadAllText($playSp, (New-Object Text.UTF8Encoding($false)))
        & $check ((-not $resUntouched.SettingsUpdated) -and (-not $resUntouched.Dirty) -and ($afterUntouched -ceq $playSeedText) -and (-not $resUntouched.Env.ContainsKey('XIAOHU_FLIP_COVER')) -and (-not $resUntouched.Env.ContainsKey('GTA6_RENDER_SCALE'))) 'Play with untouched controls leaves victory-settings.txt verbatim and lets hand-set lines win'

        # (b) Flip Cover changed in session to off: only XIAOHU_FLIP_COVER updated in place; every other line/comment stays in order.
        $resFlip = Resolve-LauncherPlayLaunch -SettingsPath $playSp -Mode '3' -RenderScale 'medium' -FlipCover 'off' -FlipCoverChangedInSession $true
        $flipLines = @((Read-VictorySettingsLines $playSp))
        & $check ($resFlip.SettingsUpdated -and $resFlip.Env['XIAOHU_FLIP_COVER'] -eq '0' -and (-not $resFlip.Env.ContainsKey('GTA6_RENDER_SCALE')) -and
            $flipLines.Count -eq 9 -and
            $flipLines[0] -ceq '# hand-added player settings' -and
            $flipLines[1] -ceq 'XIAOHU_RT_COUNTERS=1' -and
            $flipLines[2] -ceq 'XIAOHU_STREAM_BUDGET=2200' -and
            $flipLines[3] -ceq 'VICTORY_RAM16_PROFILE=1' -and
            $flipLines[4] -ceq 'XIAOHU_FLIP_COVER=0' -and
            $flipLines[5] -ceq 'XIAOHU_UPSCALER_SCALE=0.6' -and
            $flipLines[6] -ceq 'CUSTOM_USER_NOTE=keep_me' -and
            $flipLines[7] -ceq '' -and
            $flipLines[8] -ceq '; trailing comment') 'Play with Flip Cover changed in session updates XIAOHU_FLIP_COVER in place while keeping all foreign lines and comments in order'

        # (c) Render Scale changed to high AND Mode changed to 3 in session: updates scale and RAM16 in place, keeping hand-added switches & comments.
        $resScaleMode = Resolve-LauncherPlayLaunch -SettingsPath $playSp -Mode '3' -RenderScale 'high' -FlipCover 'off' -ModeChangedInSession $true -RenderScaleChangedInSession $true
        $smLines = @((Read-VictorySettingsLines $playSp))
        & $check ($resScaleMode.SettingsUpdated -and
            $smLines.Count -eq 9 -and
            $smLines[1] -ceq 'XIAOHU_RT_COUNTERS=1' -and
            $smLines[2] -ceq 'XIAOHU_STREAM_BUDGET=2200' -and
            $smLines[3] -ceq 'VICTORY_RAM16_PROFILE=0' -and
            $smLines[4] -ceq 'XIAOHU_FLIP_COVER=0' -and
            $smLines[5] -ceq 'XIAOHU_UPSCALER_SCALE=0.75' -and
            $smLines[6] -ceq 'CUSTOM_USER_NOTE=keep_me' -and
            $smLines[8] -ceq '; trailing comment') 'Play with Mode + Render Scale changed in session updates owned keys in place while keeping XIAOHU_RT_COUNTERS, XIAOHU_STREAM_BUDGET, and comments in order'

        # (c2) Pipeline LRU cap checkbox: Get-PlayCommand + launcher.ini + settings-keep + eligibility.
        $cPipeOff = Get-PlayCommand '3' -PipelineLruCap 'off' -PipelineLruCapEligible $true
        $cPipeOn = Get-PlayCommand '3' -PipelineLruCap 'on' -PipelineLruCapEligible $true
        $cPipeInelig = Get-PlayCommand '3' -PipelineLruCap 'on' -PipelineLruCapEligible $false
        & $check ((-not $cPipeOff.Env.ContainsKey('XIAOHU_PIPELINE_LRU_CAP')) -and $cPipeOn.Env['XIAOHU_PIPELINE_LRU_CAP'] -eq '2000' -and (-not $cPipeInelig.Env.ContainsKey('XIAOHU_PIPELINE_LRU_CAP'))) 'Get-PlayCommand passes XIAOHU_PIPELINE_LRU_CAP=2000 only when ticked and eligible'
        $pipeIniDir = Join-Path $tmp 'pipecap-ini'; New-Item -ItemType Directory -Force $pipeIniDir | Out-Null
        & $check ((Get-SavedPipelineLruCap $pipeIniDir) -eq 'off') 'pipeline_lru_cap defaults to off when launcher.ini is absent'
        $null = Set-SavedPipelineLruCap $pipeIniDir 'on'
        & $check ((Get-SavedPipelineLruCap $pipeIniDir) -eq 'on') 'pipeline_lru_cap=on saves and reads back from launcher.ini'
        $null = Set-SavedPipelineLruCap $pipeIniDir 'off'
        & $check ((Get-SavedPipelineLruCap $pipeIniDir) -eq 'off') 'pipeline_lru_cap=off saves and reads back from launcher.ini'
        $pipeKeepSp = Join-Path $pipeIniDir $SettingsName
        $pipeSeedText = "# user pipe cap`r`nXIAOHU_PIPELINE_LRU_CAP=1500`r`n"
        [IO.File]::WriteAllText($pipeKeepSp, $pipeSeedText, (New-Object Text.UTF8Encoding($false)))
        $resPipeUntouched = Resolve-LauncherPlayLaunch -SettingsPath $pipeKeepSp -Mode '3' -PipelineLruCap 'on' -PipelineLruCapEligible $true
        & $check ((-not $resPipeUntouched.SettingsUpdated) -and (-not $resPipeUntouched.Env.ContainsKey('XIAOHU_PIPELINE_LRU_CAP')) -and ([IO.File]::ReadAllText($pipeKeepSp, (New-Object Text.UTF8Encoding($false))) -ceq $pipeSeedText)) 'Pipeline LRU cap untouched leaves hand-added XIAOHU_PIPELINE_LRU_CAP=1500 intact'
        $resPipeChanged = Resolve-LauncherPlayLaunch -SettingsPath $pipeKeepSp -Mode '3' -PipelineLruCap 'on' -PipelineLruCapEligible $true -PipelineLruCapChangedInSession $true
        $pipeChangedLines = @((Read-VictorySettingsLines $pipeKeepSp))
        & $check ($resPipeChanged.SettingsUpdated -and $resPipeChanged.Env['XIAOHU_PIPELINE_LRU_CAP'] -eq '2000' -and $pipeChangedLines[0] -ceq '# user pipe cap' -and $pipeChangedLines[1] -ceq 'XIAOHU_PIPELINE_LRU_CAP=2000') 'Pipeline LRU cap changed in session updates XIAOHU_PIPELINE_LRU_CAP in place while keeping comments'
        $elNvSsd = Get-PipelineLruCapEligibility -GpuName 'NVIDIA GeForce RTX 4070' -CacheSsd @{ IsSsd = $true; Reason = 'SSD' }
        $elAmdSsd = Get-PipelineLruCapEligibility -GpuName 'AMD Radeon RX 7900 XTX' -CacheSsd @{ IsSsd = $true; Reason = 'SSD' }
        $elNvHdd = Get-PipelineLruCapEligibility -GpuName 'NVIDIA GeForce RTX 3070' -CacheSsd @{ IsSsd = $false; Reason = 'hard disk (seek penalty)' }
        $elBothBad = Get-PipelineLruCapEligibility -GpuName 'Intel Arc B580' -CacheSsd @{ IsSsd = $false; Reason = 'USB drive' }
        & $check ($elNvSsd.Eligible -and (-not $elAmdSsd.Eligible) -and ($elAmdSsd.Reason -like '*NVIDIA*') -and (-not $elNvHdd.Eligible) -and ($elNvHdd.Reason -like '*SSD*') -and (-not $elBothBad.Eligible) -and ($elBothBad.Reason -like '*NVIDIA*') -and ($elBothBad.Reason -like '*SSD*')) 'Get-PipelineLruCapEligibility enables NVIDIA+SSD and blocks non-NVIDIA or non-SSD with reason'
        $liveSsd = Get-CacheDriveSsdStatus $tmp
        & $check ($null -ne $liveSsd -and $liveSsd.ContainsKey('IsSsd') -and $liveSsd.ContainsKey('Reason')) "Get-CacheDriveSsdStatus probes temp folder without throwing (IsSsd=$($liveSsd.IsSsd), Reason=$($liveSsd.Reason))"
        $selfSrc = [IO.File]::ReadAllText($PSCommandPath)
        & $check (($selfSrc -like '*x:Name="PipeLruCapChk"*') -and ($selfSrc -like '*x:Name="PipeLruCapReason"*')) 'launcher XAML defines PipeLruCapChk checkbox and PipeLruCapReason label'

        # (d) UTF-16LE victory-settings.txt survives launcher read + F1 save intact as plain UTF-8.
        $u16Dir = Join-Path $tmp 'utf16-keep'
        New-Item -ItemType Directory -Force $u16Dir | Out-Null
        $u16Sp = Join-Path $u16Dir $SettingsName
        $u16Raw = "# utf16 user note`r`nXIAOHU_RT_COUNTERS=1`r`nVICTORY_HW_RT=0`r`nXIAOHU_STREAM_BUDGET=2200`r`nVICTORY_RAM16_PROFILE=1`r`n"
        [IO.File]::WriteAllBytes($u16Sp, [byte[]](0xFF, 0xFE) + [Text.Encoding]::Unicode.GetBytes($u16Raw))
        $u16Info = @{}
        $u16Entries = Read-SettingsFile $u16Sp $u16Info
        Apply-F1SettingToEntries $model0.ItemsById['ray_tracing'].Spec 'on' $u16Entries $model0.Header
        Write-SettingsFile $u16Sp $u16Entries
        $u16OutLines = @((Read-VictorySettingsLines $u16Sp))
        & $check ($u16Info.Bom -and
            $u16OutLines[1] -ceq '# utf16 user note' -and
            $u16OutLines[2] -ceq 'XIAOHU_RT_COUNTERS=1' -and
            $u16OutLines[3] -ceq 'VICTORY_HW_RT=1' -and
            $u16OutLines[4] -ceq 'XIAOHU_STREAM_BUDGET=2200' -and
            $u16OutLines[5] -ceq 'VICTORY_RAM16_PROFILE=1') 'UTF-16LE victory-settings.txt survives launcher F1 save with all hand-added lines and comments in order'

        # (e) Saving a setting clears stale non-empty alias keys (e.g. XIAOHU_HW_RT) only when present.
        $aliasDir = Join-Path $tmp 'rt-alias-clear'
        New-Item -ItemType Directory -Force $aliasDir | Out-Null
        $aliasSp = Join-Path $aliasDir $SettingsName
        [IO.File]::WriteAllText($aliasSp, "# keep me`r`nXIAOHU_HW_RT=1`r`nVICTORY_HW_RT=1`r`nXIAOHU_CUSTOM=42`r`n", [Text.UTF8Encoding]::new($false))
        $aliasEntries = Read-SettingsFile $aliasSp
        Apply-F1SettingToEntries $model0.ItemsById['ray_tracing'].Spec 'off' $aliasEntries $model0.Header
        Write-SettingsFile $aliasSp $aliasEntries
        $aliasMap = Get-EntriesKeyMap (Read-SettingsFile $aliasSp)
        & $check ($aliasMap['VICTORY_HW_RT'] -eq '0' -and
            $aliasMap.ContainsKey('XIAOHU_HW_RT') -and
            $aliasMap['XIAOHU_HW_RT'] -eq '' -and
            $aliasMap['XIAOHU_CUSTOM'] -eq '42') 'saving ray_tracing clears stale XIAOHU_HW_RT alias while preserving custom lines'
        $noAliasDir = Join-Path $tmp 'rt-no-alias'
        New-Item -ItemType Directory -Force $noAliasDir | Out-Null
        $noAliasSp = Join-Path $noAliasDir $SettingsName
        [IO.File]::WriteAllText($noAliasSp, "VICTORY_HW_RT=1`r`n", [Text.UTF8Encoding]::new($false))
        $noAliasEntries = Read-SettingsFile $noAliasSp
        Apply-F1SettingToEntries $model0.ItemsById['ray_tracing'].Spec 'off' $noAliasEntries $model0.Header
        Write-SettingsFile $noAliasSp $noAliasEntries
        $noAliasMap = Get-EntriesKeyMap (Read-SettingsFile $noAliasSp)
        & $check ($noAliasMap['VICTORY_HW_RT'] -eq '0' -and -not $noAliasMap.ContainsKey('XIAOHU_HW_RT')) 'saving ray_tracing does not synthesize XIAOHU_HW_RT when absent'

        # 9b. Prebuild choice decision, time estimate, progress parser, disk check, and launcher.ini preference round-trip.
        $lcPath = Join-Path $scripts 'launch-checks.ps1'
        . $lcPath
        $stAllBuilt = @{ PrebuildScope = 'all'; DriverChanged = $false; V3Listed = 1; ListedTotal = 83604; WarmCount = 83604; CommonTarget = 6545; CacheFreeMB = [int64]100000; DriverCacheFreeMB = [int64]20000 }
        $stNone     = @{ PrebuildScope = 'none'; DriverChanged = $false; V3Listed = 1; ListedTotal = 83604; WarmCount = 0; CommonTarget = 6545; CacheFreeMB = [int64]100000; DriverCacheFreeMB = [int64]20000 }
        $stDriver   = @{ PrebuildScope = 'all'; DriverChanged = $true; V3Listed = 1; ListedTotal = 83604; WarmCount = 83604; CommonTarget = 6545; CacheFreeMB = [int64]100000; DriverCacheFreeMB = [int64]20000 }
        $stResumed  = @{ PrebuildScope = 'none'; DriverChanged = $false; V3Listed = 1; ListedTotal = 83604; WarmCount = 20000; CommonTarget = 6545; CacheFreeMB = [int64]100000; DriverCacheFreeMB = [int64]20000 }
        $stCommon   = @{ PrebuildScope = 'used'; DriverChanged = $false; V3Listed = 1; ListedTotal = 83604; WarmCount = 6545; CommonTarget = 6545; CacheFreeMB = [int64]100000; DriverCacheFreeMB = [int64]20000 }

        $dBuilt = Resolve-PrebuildDecision $stAllBuilt 'ask'
        & $check ((-not $dBuilt.ShowChoice) -and $dBuilt.Action -eq 'launch') 'prebuild decision hides dialog and launches when all shaders are built for this card/driver/version'
        $dNone = Resolve-PrebuildDecision $stNone 'ask'
        & $check ($dNone.ShowChoice -and $dNone.Action -eq 'prompt' -and $dNone.DefaultChoice -eq 'common') 'prebuild decision prompts with default Build the common ones when shaders are not built'
        $dDrv = Resolve-PrebuildDecision $stDriver 'ask'
        & $check ($dDrv.ShowChoice -and $dDrv.Action -eq 'prompt' -and $dDrv.RemainingAll -eq 83604) 'prebuild decision prompts again when GPU driver changes'
        $dRes = Resolve-PrebuildDecision $stResumed 'ask'
        & $check ($dRes.ShowChoice -and $dRes.Resuming -and $dRes.RemainingAll -eq 63604) 'prebuild decision detects resumed build and subtracts already-cached pipelines'
        $dRemAll = Resolve-PrebuildDecision $stNone 'all'
        & $check ((-not $dRemAll.ShowChoice) -and $dRemAll.Action -eq 'build_all') 'remembered choice Build all skips prompt and builds all'
        $dRemComBuilt = Resolve-PrebuildDecision $stCommon 'common'
        & $check ((-not $dRemComBuilt.ShowChoice) -and $dRemComBuilt.Action -eq 'launch') 'remembered choice Build common launches directly when common shaders are already built'
        $dRemComCold = Resolve-PrebuildDecision $stNone 'common'
        & $check ((-not $dRemComCold.ShowChoice) -and $dRemComCold.Action -eq 'build_common') 'remembered choice Build common builds common shaders when missing'
        $dRemNow = Resolve-PrebuildDecision $stNone 'now'
        & $check ((-not $dRemNow.ShowChoice) -and $dRemNow.Action -eq 'launch_now') 'remembered choice Play now skips prompt and launches directly'

        $e16 = Get-PrebuildTimeEstimate -LogicalThreads 16 -RemainingPipelines 83604 -UsedOnly:$false -HasTranslatedShaders:$true
        $e8  = Get-PrebuildTimeEstimate -LogicalThreads 8  -RemainingPipelines 83604 -UsedOnly:$false -HasTranslatedShaders:$true
        $eRef = Get-PrebuildTimeEstimate -LogicalThreads 16 -RemainingPipelines 12000 -UsedOnly:$false -MeasuredRate 200.0
        & $check ($e8.Seconds -gt $e16.Seconds -and $e16.Minutes -ge 5 -and $eRef.Refined -and $eRef.Text -like '*left*') 'time estimator scales with CPU threads and refines live from measured rate'

        $pLine = ConvertFrom-PreloadProgressLine '[preload] 12450 / 83604 (14.9%) | cached: 1000 | compiled: 11450 | failed: 0 | 185.4/s | 67s | eta: 365s'
        $pTr   = ConvertFrom-PreloadProgressLine '[preload] phase=translate 1200 / 4332 (27.7%) | 85.0/s | 14s'
        $pMil  = ConvertFrom-PreloadProgressLine '[preload] milestone=tier1_ready done=6582 / 88668 | cached: 900 | compiled: 5648 | failed: 34 | 42s'
        & $check ($pLine.Kind -eq 'compile' -and $pLine.Done -eq 12450 -and $pLine.EtaSec -eq 365 -and $pTr.Kind -eq 'translate' -and $pTr.Done -eq 1200 -and $pMil.Kind -eq 'milestone' -and $pMil.Name -eq 'tier1_ready' -and $pMil.Done -eq 6582 -and $pMil.Total -eq 88668) 'preload progress parser extracts count, rate, ETA, and tier1_ready milestone'

        $barStage2Tr = Get-PrebuildBarState $pTr $true 44.5 $true
        & $check ($barStage2Tr.Value -eq 44.5 -and $barStage2Tr.Count -eq '44.5% (step 2 of 2)' -and $barStage2Tr.Detail -like 'Menu and common shaders ready*') 'stage-2 translate keeps bar monotonic and does not regress step label after tier1_ready'

        & $check ((-not (Test-LauncherEarlyStart '')) -and (-not (Test-LauncherEarlyStart '0')) -and (-not (Test-LauncherEarlyStart 'off')) -and (Test-LauncherEarlyStart '1') -and (Test-LauncherEarlyStart 'ON') -and (Test-LauncherEarlyStart 'true')) 'XIAOHU_LAUNCHER_EARLY_START helper defaults off and accepts 1/on/true/yes'

        # One bar for both steps: it never moves back, and the percent in the text is the bar's value.
        $barShown = 0.0; $barOk = $true; $barSeen = $false
        $barLines = @(
            '[preload] phase=translate 10 / 6158 (0.2%) | 40.0/s | 1s',
            '[preload] phase=translate 3079 / 6158 (50.0%) | 41.0/s | 75s',
            '[preload] phase=translate 6158 / 6158 (100.0%) | 41.0/s | 150s',
            '[preload] 34 / 6567 (0.5%) | cached: 0 | compiled: 34 | failed: 0 | 30.0/s | 151s',
            '[preload] 3284 / 6567 (50.0%) | cached: 0 | compiled: 3284 | failed: 0 | 31.0/s | 256s | eta: 105s',
            '[preload] 6567 / 6567 (100.0%) | cached: 0 | compiled: 6533 | failed: 34 | 31.0/s | 362s | eta: 0s'
        )
        $barValues = @()
        foreach ($bl in $barLines) {
            $bp = ConvertFrom-PreloadProgressLine $bl
            if ($bp.Kind -eq 'translate') { $barSeen = $true }
            $bs = Get-PrebuildBarState $bp $barSeen $barShown
            if ($bs.Value -lt $barShown -or -not $bs.Count.StartsWith($bs.Value.ToString('N1', [Globalization.CultureInfo]::InvariantCulture) + '%')) { $barOk = $false }
            $barShown = $bs.Value; $barValues += $bs.Value
        }
        $barWarm = Get-PrebuildBarState (ConvertFrom-PreloadProgressLine '[preload] 3284 / 6567 (50.0%) | cached: 3000 | compiled: 284 | failed: 0 | 31.0/s | 9s | eta: 105s') $false 0.0
        & $check ($barOk -and [Math]::Abs($barValues[1] - 20.0) -lt 0.01 -and [Math]::Abs($barValues[2] - 40.0) -lt 0.01 -and [Math]::Abs($barValues[4] - 70.0) -lt 0.01 -and $barValues[5] -eq 100.0 -and $barWarm.Value -eq 50.0 -and $barWarm.Count -eq '50.0%') 'shader-build bar: one bar for both steps, never moves back, the percent shown is the bar''s value'

        $dwLow = Get-PrebuildDiskWarning 1000 20000 $false
        $dwOk  = Get-PrebuildDiskWarning 50000 25000 $false
        & $check (($dwLow -like 'Low disk space*') -and ($dwOk -eq '')) 'disk space check warns plainly when short and stays silent when sufficient'

        # 9b2. Optional ahead-of-time shader preparation: half-RAM worker cap, time estimate, driver cache drive info, and CRLF ASCII scripts.
        & $check ((Get-ArchivePrepareWorkers 16 8192) -eq 2 -and (Get-ArchivePrepareWorkers 16 16384) -eq 8 -and (Get-ArchivePrepareWorkers 12 16259) -eq 8 -and (Get-ArchivePrepareWorkers 8 16259) -eq 5 -and (Get-ArchivePrepareWorkers 4 16259) -eq 2 -and (Get-ArchivePrepareWorkers 16 24576) -eq 8 -and (Get-ArchivePrepareWorkers 16 32768) -eq 12 -and (Get-ArchivePrepareWorkers 32 65536) -eq 16 -and (Get-ArchivePrepareWorkers 64 131072) -eq 24) 'Get-ArchivePrepareWorkers mirrors make.rs half-RAM worker cap across 8-128 GB'
        $apCold = Get-ArchivePrepareEstimate -LogicalThreads 16 -RamMB 32768 -AlreadyCached 0
        $apHalf = Get-ArchivePrepareEstimate -LogicalThreads 16 -RamMB 32768 -AlreadyCached 4300
        $apDone = Get-ArchivePrepareEstimate -LogicalThreads 16 -RamMB 32768 -AlreadyCached 8600
        & $check ($apCold.Workers -eq 12 -and $apCold.Minutes -ge 7 -and $apHalf.Seconds -lt $apCold.Seconds -and $apDone.Remaining -eq 0) 'Get-ArchivePrepareEstimate scales by half-RAM workers and remaining pipelines'
        $diSame = Get-DriverShaderCacheDriveInfo -CacheDir 'C:\Users\p\AppData\Local\victory\cache' -LocalAppData 'C:\Users\p\AppData\Local' -DriverFreeMBOverride 20480 -CacheFreeMBOverride 20480
        $diSep  = Get-DriverShaderCacheDriveInfo -CacheDir 'E:\cache' -LocalAppData 'C:\Users\p\AppData\Local' -DriverFreeMBOverride 20480 -CacheFreeMBOverride 20480
        $diAuto = Get-DriverShaderCacheDriveInfo -CacheDir 'E:\cache' -SettingsMap @{ XIAOHU_NV_DXCACHE_DIR = 'auto' } -LocalAppData 'C:\Users\p\AppData\Local' -DriverFreeMBOverride 20480 -CacheFreeMBOverride 20480
        $diLow  = Get-DriverShaderCacheDriveInfo -CacheDir 'E:\cache' -LocalAppData 'C:\Users\p\AppData\Local' -DriverFreeMBOverride 1024 -CacheFreeMBOverride 20480
        $diWarn = Get-DriverShaderCacheDriveInfo -CacheDir 'E:\cache' -LocalAppData 'C:\Users\p\AppData\Local' -DriverFreeMBOverride 2048 -CacheFreeMBOverride 20480
        & $check ($diSame.SameDrive -and $diSame.DriverDrive -eq 'C:' -and -not $diSame.TooLow -and -not $diSame.Warning) 'Get-DriverShaderCacheDriveInfo handles same-drive layout cleanly'
        & $check ((-not $diSep.SameDrive) -and $diSep.DriverDrive -eq 'C:' -and $diSep.CacheDrive -eq 'E:' -and $diAuto.DriverDrive -eq 'E:' -and $diAuto.SameDrive) 'Get-DriverShaderCacheDriveInfo separates C:/E: drives and honors XIAOHU_NV_DXCACHE_DIR=auto'
        & $check (($diLow.TooLow -like 'Not enough free disk space*C:*') -and ($diWarn.Warning -like 'Low disk space*C:*')) 'Get-DriverShaderCacheDriveInfo warns and blocks plainly when driver cache drive is low'
        $prepFilesOk = $true
        foreach ($pf in @((Join-Path $repo 'PREPARE-SHADERS.cmd'), (Join-Path $scripts 'prepare-shaders.ps1'))) {
            if (-not (Test-Path -LiteralPath $pf -PathType Leaf)) { $prepFilesOk = $false; break }
            $rawB = [IO.File]::ReadAllBytes($pf)
            if (($rawB | Where-Object { $_ -gt 127 }).Count -gt 0) { $prepFilesOk = $false; break }
            for ($bi = 0; $bi -lt $rawB.Length; $bi++) {
                if ($rawB[$bi] -eq 10 -and ($bi -eq 0 -or $rawB[$bi - 1] -ne 13)) { $prepFilesOk = $false; break }
            }
        }
        $pfgBytes = [IO.File]::ReadAllBytes((Join-Path $repo 'PLAY_FRAMEGEN.cmd'))
        if (($pfgBytes | Where-Object { $_ -gt 127 }).Count -gt 0) { $prepFilesOk = $false }
        $prepAstErrs = $null
        $null = [System.Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts 'prepare-shaders.ps1'), [ref]$null, [ref]$prepAstErrs)
        & $check ($prepFilesOk -and $prepAstErrs.Count -eq 0) 'PREPARE-SHADERS.cmd and scripts\prepare-shaders.ps1 are CRLF ASCII only, PLAY_FRAMEGEN.cmd is ASCII only, and prepare-shaders.ps1 parses cleanly'

        # The launcher's own helper runs of the program are not "the game is already running".
        $gclGame = Test-GameCommandLine '"E:\x\target\release\victory.exe" run --execute "E:\g\game.exe" --console series-s'
        $gclKey = Test-GameCommandLine '"E:\x\victory.exe" shader-key'
        $gclSchema = Test-GameCommandLine 'victory.exe settings-schema'
        $gclBuild = Test-GameCommandLine '"E:\x\victory.exe" preload --used --cancel-file "E:\c\f.flag"'
        $gclBuildAsked = Test-GameCommandLine '"E:\x\victory.exe" preload --used' -IncludeBuilds
        $gclUnknown = (Test-GameCommandLine '') -and (Test-GameCommandLine '"E:\x y\victory.exe"')
        & $check ($gclGame -and -not $gclKey -and -not $gclSchema -and -not $gclBuild -and $gclBuildAsked -and $gclUnknown) 'only the game counts as a running game: helper runs and shader builds of the same program do not'

        # Windowless leftover processes from this folder are separated from starting-up processes, active windowed games, and other folders.
        $splitProcs = Split-RunningGameProcesses -RepoRoot 'E:\Games\Xiaohu' -StartupGraceSeconds 20 -Processes @(
            [pscustomobject]@{ ProcessId = 100; ExecutablePath = 'E:\Games\Xiaohu\target\release\victory.exe'; HasWindow = $false; AgeSeconds = 4.5 },
            [pscustomobject]@{ ProcessId = 101; ExecutablePath = 'E:\Games\Xiaohu\target\release\victory.exe'; HasWindow = $false; AgeSeconds = 45.0 },
            [pscustomobject]@{ ProcessId = 102; ExecutablePath = 'E:\Games\Xiaohu\target\release\victory.exe'; HasWindow = $true;  AgeSeconds = 5.0 },
            [pscustomobject]@{ ProcessId = 103; ExecutablePath = 'D:\Other\victory.exe'; HasWindow = $false; AgeSeconds = 60.0 }
        )
        & $check ($splitProcs.Windowed.Count -eq 1 -and $splitProcs.Windowed[0].ProcessId -eq 102 -and $splitProcs.StartingUpLocal.Count -eq 1 -and $splitProcs.StartingUpLocal[0].ProcessId -eq 100 -and $splitProcs.WindowlessLocal.Count -eq 1 -and $splitProcs.WindowlessLocal[0].ProcessId -eq 101 -and $splitProcs.WindowlessOther.Count -eq 1 -and $splitProcs.WindowlessOther[0].ProcessId -eq 103) 'Split-RunningGameProcesses separates windowed games, starting-up processes, local windowless leftovers, and other folders'

        # Leftover decision logic must never prompt to terminate while starting up or while an XGameSave commit is in flight.
        $decAllow    = Get-LeftoverGameDecision -Split @{ Windowed = @(); StartingUpLocal = @(); WindowlessLocal = @(); WindowlessOther = @() } -SaveInFlight $false
        $decWin      = Get-LeftoverGameDecision -Split @{ Windowed = @($splitProcs.Windowed); StartingUpLocal = @(); WindowlessLocal = @($splitProcs.WindowlessLocal); WindowlessOther = @() } -SaveInFlight $false
        $decStart    = Get-LeftoverGameDecision -Split @{ Windowed = @(); StartingUpLocal = @($splitProcs.StartingUpLocal); WindowlessLocal = @($splitProcs.WindowlessLocal); WindowlessOther = @() } -SaveInFlight $false
        $decWaitSave = Get-LeftoverGameDecision -Split @{ Windowed = @(); StartingUpLocal = @(); WindowlessLocal = @($splitProcs.WindowlessLocal); WindowlessOther = @() } -SaveInFlight $true
        $decPrompt   = Get-LeftoverGameDecision -Split @{ Windowed = @(); StartingUpLocal = @(); WindowlessLocal = @($splitProcs.WindowlessLocal); WindowlessOther = @() } -SaveInFlight $false
        $decOther    = Get-LeftoverGameDecision -Split @{ Windowed = @(); StartingUpLocal = @(); WindowlessLocal = @(); WindowlessOther = @($splitProcs.WindowlessOther) } -SaveInFlight $false
        & $check ($decAllow.Action -eq 'allow' -and $decWin.Action -eq 'block-windowed' -and $decStart.Action -eq 'block-starting' -and $decWaitSave.Action -eq 'wait-save' -and $decPrompt.Action -eq 'prompt-leftover' -and $decOther.Action -eq 'block-other') 'Get-LeftoverGameDecision blocks starting-up games and waits on in-flight saves before ever prompting'

        # Unknown/negative/NaN process age and unfiltered CIM fallback must fail safe into StartingUpLocal (never offer to kill).
        $splitUnknown = Split-RunningGameProcesses -RepoRoot 'E:\Games\Xiaohu' -StartupGraceSeconds 20 -Processes @(
            [pscustomobject]@{ ProcessId = 201; ExecutablePath = 'E:\Games\Xiaohu\target\release\victory.exe'; HasWindow = $false; AgeSeconds = -1.0 },
            [pscustomobject]@{ ProcessId = 202; ExecutablePath = 'E:\Games\Xiaohu\target\release\victory.exe'; HasWindow = $false; AgeSeconds = $null },
            [pscustomobject]@{ ProcessId = 203; ExecutablePath = 'E:\Games\Xiaohu\target\release\victory.exe'; HasWindow = $false; AgeSeconds = [double]::NaN },
            [pscustomobject]@{ ProcessId = 204; ExecutablePath = 'E:\Games\Xiaohu\target\release\victory.exe'; HasWindow = $false; AgeSeconds = 60.0; CommandLineUnknown = $true }
        )
        $decUnknown = Get-LeftoverGameDecision -Split $splitUnknown -SaveInFlight $false
        & $check ($splitUnknown.StartingUpLocal.Count -eq 4 -and $splitUnknown.WindowlessLocal.Count -eq 0 -and $decUnknown.Action -eq 'block-starting') 'Split-RunningGameProcesses treats unknown/negative/NaN age and unknown command line as starting up (never offers to kill)'

        # Wait-LeftoverPollSlice pumps the UI callback across slices so status text repaints during grace/save waits.
        $pumpState = @{ Hits = 0 }
        Wait-LeftoverPollSlice -Milliseconds 60 -SliceMs 25 -Pump { $pumpState.Hits++ }
        & $check ($pumpState.Hits -ge 3) 'Wait-LeftoverPollSlice pumps UI dispatcher across poll slices'

        # Test-SaveCommitInFlight distinguishes fresh v<N>.new staging dirs from committed v<N> and stale .new dirs, and decision logging writes UTF-8 no-BOM lines.
        $saveProbeDir = Join-Path $tmp 'save-inflight-probe'
        $saveSlotDir = Join-Path $saveProbeDir '0000000000000001\default\slot0~1234'
        New-Item -ItemType Directory -Force -Path (Join-Path $saveSlotDir 'v1') | Out-Null
        $scCommittedOnly = Test-SaveCommitInFlight -SavesDir $saveProbeDir
        $newStageDir = Join-Path $saveSlotDir 'v2.new'
        New-Item -ItemType Directory -Force -Path $newStageDir | Out-Null
        $scFresh = Test-SaveCommitInFlight -SavesDir $saveProbeDir -FreshSeconds 30
        $scStale = Test-SaveCommitInFlight -SavesDir $saveProbeDir -FreshSeconds 30 -NowUtc ([datetime]::UtcNow.AddMinutes(5))
        $logProbeDir = Join-Path $tmp 'leftover-log-probe'
        $logProbeFile = Write-LeftoverDecisionLog -Decision 'wait-save' -Detail 'unit-test' -ProcessIds @(101) -SaveInFlight $true -LogsDir $logProbeDir
        $logProbeText = if ($logProbeFile -and (Test-Path -LiteralPath $logProbeFile)) { [IO.File]::ReadAllText($logProbeFile) } else { '' }
        & $check ((-not $scCommittedOnly) -and $scFresh -and (-not $scStale) -and ($logProbeText -like '*decision=wait-save*pids=101*save_in_flight=true*')) 'Test-SaveCommitInFlight detects active v<N>.new commits (not stale/committed) and Write-LeftoverDecisionLog records decisions'

        # Incomplete/cloud/missing/valid game executable check.
        $ghMiss = Get-GameExeHealth (Join-Path $tmp 'no-such-game-dir')
        $ghInc = Get-GameExeHealth $fake
        $ghOkDir = Join-Path $tmp 'Fake Complete Game'
        New-Item -ItemType Directory -Force $ghOkDir | Out-Null
        $ghOkExe = Join-Path $ghOkDir 'game_scarlett_master.exe'
        $ghFs = [IO.File]::Create($ghOkExe)
        try { $ghFs.SetLength(1MB + 64) } finally { $ghFs.Dispose() }
        $ghOk = Get-GameExeHealth $ghOkDir
        $ghCloudDir = Join-Path $tmp 'Fake Cloud Game'
        New-Item -ItemType Directory -Force $ghCloudDir | Out-Null
        $ghCloudExe = Join-Path $ghCloudDir 'game_scarlett_master.exe'
        $ghCfs = [IO.File]::Create($ghCloudExe)
        try { $ghCfs.SetLength(1MB + 64) } finally { $ghCfs.Dispose() }
        [IO.File]::SetAttributes($ghCloudExe, ([IO.File]::GetAttributes($ghCloudExe) -bor [IO.FileAttributes]::Offline))
        $ghCloud = Get-GameExeHealth $ghCloudDir
        [IO.File]::SetAttributes($ghCloudExe, [IO.FileAttributes]::Normal)
        & $check ($ghMiss.State -eq 'missing' -and $ghInc.State -eq 'incomplete' -and $ghInc.Bytes -eq 0 -and $ghCloud.State -eq 'cloud' -and $ghOk.State -eq 'ok' -and (Format-ShortBytes 0) -eq '0 bytes' -and (Format-ShortBytes 2048) -eq '2 KB') 'Get-GameExeHealth distinguishes missing, incomplete (<1 MB), cloud placeholder, and full-size game executables'

        # A REAL child process, read the way the shader-build window reads the build (v3.1.0 ended the whole
        # launcher here: its output handler was a script block called on a thread without a runspace).
        $rpPsi = New-Object Diagnostics.ProcessStartInfo($env:ComSpec, '/c "echo Preloading 5 pipelines& echo [preload] 3 / 5 (60.0%) ^| cached: 1 ^| compiled: 2 ^| failed: 0 ^| 9.5/s ^| 1s ^| eta: 1s& echo on the error stream 1>&2& ping -n 2 127.0.0.1 >nul& echo last line"')
        $rpPsi.UseShellExecute = $false; $rpPsi.CreateNoWindow = $true; $rpPsi.RedirectStandardOutput = $true; $rpPsi.RedirectStandardError = $true
        $rpProc = New-Object Diagnostics.Process; $rpProc.StartInfo = $rpPsi
        [void]$rpProc.Start()
        $rpReads = Start-ProcessLineReads $rpProc
        $rpQueue = New-Object 'System.Collections.Concurrent.ConcurrentQueue[string]'
        $rpEarly = 0; $rpUntil = (Get-Date).AddSeconds(20)
        while (-not $rpProc.HasExited -and (Get-Date) -lt $rpUntil) { $rpEarly += Read-ProcessLines $rpProc $rpReads $rpQueue; Start-Sleep -Milliseconds 100 }
        [void](Read-ProcessLines $rpProc $rpReads $rpQueue -ToEnd)
        $rpAll = @($rpQueue.ToArray())
        try { $rpProc.Dispose() } catch { }
        $rpProgress = @($rpAll | ForEach-Object { ConvertFrom-PreloadProgressLine $_ } | Where-Object { $_ -and $_.Kind -eq 'compile' })
        & $check ($rpEarly -ge 3 -and $rpAll.Count -eq 4 -and ($rpAll -contains 'last line') -and (@($rpAll | Where-Object { $_ -match 'on the error stream' }).Count -eq 1) -and $rpProgress.Count -eq 1 -and $rpProgress[0].Done -eq 3) 'a real child process is read line by line while it runs (output and error streams), without event handlers'

        # Shader-build log writer: start/progress/alert/end formatting, 30s throttle, privacy masking, error swallowing, keep-10 pruning.
        $sbT0 = [datetime]::new(2026, 12, 8, 16, 0, 0)
        $sbStartFresh = Format-ShaderBuildStartLine -At $sbT0 -Scope 'common' -Threads 16 -Version 'Xiaohu test-build' -Resumed $false
        $sbStartRes   = Format-ShaderBuildStartLine -At $sbT0 -Scope 'all' -Threads 8 -Version 'Xiaohu test-build' -Resumed $true -ResumedFrom 1200 -ResumedTotal 6567
        & $check (($sbStartFresh -eq '2026-12-08 16:00:00 start: scope=common; threads=16; resumed=no; version=Xiaohu test-build') -and ($sbStartRes -eq '2026-12-08 16:00:00 start: scope=all; threads=8; resumed=yes (from 1200 of 6567); version=Xiaohu test-build')) 'shader-build log start line formats scope, threads, resumed count, and version'

        $sbProg1 = Format-ShaderBuildProgressLine -At $sbT0.AddSeconds(15) -Step 1 -Done 1200 -Total 4332 -Rate 80.0 -ElapsedSec 15 -EtaSec -1
        $sbProg2 = Format-ShaderBuildProgressLine -At $sbT0.AddSeconds(720) -Step 2 -Done 1234 -Total 6567 -Rate 1.7 -ElapsedSec 720 -EtaSec 3137
        & $check (($sbProg1 -eq '2026-12-08 16:00:15 progress: step=1; done=1200/4332; rate=80.0/s; elapsed=15s') -and ($sbProg2 -eq '2026-12-08 16:12:00 progress: step=2; done=1234/6567; rate=1.7/s; elapsed=720s; eta=3137s')) 'shader-build log progress line formats step 1 (no eta) and step 2 (with eta)'

        $sbWarnMasked = Format-ShaderBuildAlertLine -At $sbT0.AddSeconds(5) -Level 'WARNING' -Message 'Low space in C:\Users\JaneExample\AppData\Local\victory\cache for JaneExample (jane@example.com)' -ExtraNames @('JaneExample')
        $sbEndCancel = Format-ShaderBuildEndLine -At $sbT0.AddSeconds(720) -Outcome 'cancelled' -ExitCode 130 -Cached 0 -Built 1234 -Failed 0 -Total 6567 -ElapsedSec 720.0 -AvgRate 1.71
        $sbEndDone   = Format-ShaderBuildEndLine -At $sbT0.AddSeconds(300) -Outcome 'finished' -ExitCode 0 -Cached 50 -Built 6500 -Failed 17 -Total 6567 -ElapsedSec 300.0 -AvgRate 21.7
        $sbEndFail   = Format-ShaderBuildEndLine -At $sbT0.AddSeconds(3) -Outcome 'failed' -ExitCode 1 -Cached 0 -Built 0 -Failed 0 -Total 0 -ElapsedSec 3.2 -AvgRate 0.0
        & $check (($sbWarnMasked -notmatch 'JaneExample|jane@example\.com|AppData') -and ($sbWarnMasked -match 'WARNING:.*<path>') -and ($sbEndCancel -eq '2026-12-08 16:12:00 end: outcome=cancelled; exit_code=130; cached=0; built=1234; failed=0; total=6567; elapsed=720.0s; avg_rate=1.7/s') -and ($sbEndDone -match 'outcome=finished; exit_code=0; cached=50; built=6500; failed=17; total=6567') -and ($sbEndFail -match 'outcome=failed; exit_code=1;')) 'shader-build log masks paths/names in alerts and formats finished/cancelled/failed end lines'

        $thFirst = Test-ShaderBuildProgressThrottle $null $sbT0 30.0
        $thEarly = Test-ShaderBuildProgressThrottle $sbT0 $sbT0.AddSeconds(29.9) 30.0
        $thDue   = Test-ShaderBuildProgressThrottle $sbT0 $sbT0.AddSeconds(30.0) 30.0
        $thLater = Test-ShaderBuildProgressThrottle $sbT0 $sbT0.AddSeconds(45.0) 30.0
        & $check ($thFirst -and (-not $thEarly) -and $thDue -and $thLater) 'shader-build log 30-second progress throttle allows first line and blocks until 30s elapsed'

        $sbLogDir = Join-Path $tmp 'sb-log-test'
        $sbLogger = New-ShaderBuildLogger -LogsDir $sbLogDir -Scope 'common' -Threads 16 -Version 'Xiaohu test-build' -Resumed $false -StartedAt $sbT0
        Write-ShaderBuildLogLine -Logger $sbLogger -RawLine '[preload] phase=translate 100 / 1000 (10.0%) | 50.0/s | 2s' -Now $sbT0.AddSeconds(2)
        Write-ShaderBuildLogLine -Logger $sbLogger -RawLine '[preload] phase=translate 500 / 1000 (50.0%) | 50.0/s | 10s' -Now $sbT0.AddSeconds(10)
        Write-ShaderBuildLogLine -Logger $sbLogger -RawLine '[preload] WARNING: disk space low on C:\Users\JaneExample\cache' -Now $sbT0.AddSeconds(12)
        Write-ShaderBuildLogLine -Logger $sbLogger -RawLine '[preload] 120 / 6567 (1.8%) | cached: 0 | compiled: 120 | failed: 0 | 2.0/s | 35s | eta: 3223s' -Now $sbT0.AddSeconds(35)
        Write-ShaderBuildLogLine -Logger $sbLogger -RawLine '[preload] 140 / 6567 (2.1%) | cached: 0 | compiled: 140 | failed: 0 | 2.0/s | 45s | eta: 3213s' -Now $sbT0.AddSeconds(45)
        Write-ShaderBuildLogLine -Logger $sbLogger -RawLine '[preload] cancelled after 60.0s: kept 0 cached + 180 newly compiled pipelines on disk (of 6567 total; next start will resume).' -Now $sbT0.AddSeconds(60)
        Complete-ShaderBuildLog -Logger $sbLogger -ExitCode 130 -CancelRequested $true -Now $sbT0.AddSeconds(60)
        $sbWritten = @(Get-Content -LiteralPath $sbLogger.Path)
        $sbProgCount = @($sbWritten | Where-Object { $_ -match ' progress: ' }).Count
        $sbWarnCount = @($sbWritten | Where-Object { $_ -match ' WARNING: ' }).Count
        # Unwritable path (file used as directory) must swallow all errors without throwing.
        $sbBadFile = Join-Path $tmp 'sb-not-a-dir.txt'
        [IO.File]::WriteAllText($sbBadFile, 'x')
        $sbSwallowed = $true
        try {
            $sbBadLogger = New-ShaderBuildLogger -LogsDir $sbBadFile -Scope 'common' -Threads 16 -Version 'Xiaohu test-build' -StartedAt $sbT0
            Write-ShaderBuildLogLine -Logger $sbBadLogger -RawLine '[preload] WARNING: test' -Now $sbT0.AddSeconds(1)
            Complete-ShaderBuildLog -Logger $sbBadLogger -ExitCode 1 -Now $sbT0.AddSeconds(2)
        } catch { $sbSwallowed = $false }
        & $check (($sbWritten.Count -eq 5) -and ($sbProgCount -eq 2) -and ($sbWarnCount -eq 1) -and ($sbWritten[0] -match ' start: ') -and ($sbWritten[-1] -match ' end: outcome=cancelled; exit_code=130; cached=0; built=180; failed=0; total=6567;') -and ($sbWritten -join "`n") -notmatch 'JaneExample' -and $sbSwallowed) 'shader-build logger writes throttled progress, masked alerts, end line, and swallows write errors'

        $sbPruneDir = Join-Path $tmp 'sb-prune-test'
        New-Item -ItemType Directory -Force -Path $sbPruneDir | Out-Null
        [IO.File]::WriteAllText((Join-Path $sbPruneDir 'victory-nvidia-keep.log'), 'game log')
        for ($i = 1; $i -le 14; $i++) {
            $pfPath = Join-Path $sbPruneDir ('shader-build-20261208-1200{0:D2}.log' -f $i)
            [IO.File]::WriteAllText($pfPath, "log $i")
            (Get-Item -LiteralPath $pfPath).LastWriteTimeUtc = $sbT0.AddMinutes($i)
        }
        $sbRemoved = Remove-OldShaderBuildLogs -LogsDir $sbPruneDir -Keep 10
        $sbRemaining = @(Get-ChildItem -LiteralPath $sbPruneDir -Filter 'shader-build-*.log' -File | Sort-Object Name)
        $sbGameKept = Test-Path -LiteralPath (Join-Path $sbPruneDir 'victory-nvidia-keep.log') -PathType Leaf
        & $check ($sbRemoved -eq 4 -and $sbRemaining.Count -eq 10 -and $sbRemaining[0].Name -eq 'shader-build-20261208-120005.log' -and $sbRemaining[-1].Name -eq 'shader-build-20261208-120014.log' -and $sbGameKept) 'shader-build log pruning keeps only the 10 newest shader-build logs and leaves game logs untouched'

        $pbIniDir = Join-Path $tmp 'pb-ini'
        New-Item -ItemType Directory -Force -Path $pbIniDir | Out-Null
        Write-LauncherIni $pbIniDir @{ mode = '3' }
        Save-PrebuildChoice $pbIniDir 'all'
        $pbRead = Get-SavedPrebuildChoice $pbIniDir
        $pbIniAll = Read-LauncherIni $pbIniDir
        & $check ($pbRead -eq 'all' -and $pbIniAll['mode'] -eq '3') 'prebuild_choice round-trips in launcher.ini while preserving mode'

        # 9c. Launcher icon loading + silent fallback, Close-while-playing setting & watch state machine, and last-run banner parsing.
        $icoAsset = Join-Path $repo 'assets\xiaohu.ico'
        $pngAsset = Join-Path $repo 'assets\xiaohu.png'
        & $check ((Test-Path -LiteralPath $icoAsset -PathType Leaf) -and (Test-Path -LiteralPath $pngAsset -PathType Leaf)) 'assets\xiaohu.ico and assets\xiaohu.png exist'
        $icoOk = $false
        $icoMissingNull = $false
        $icoCorruptNull = $false
        try {
            Add-Type -AssemblyName PresentationCore -ErrorAction SilentlyContinue
            $loadedIcon = Get-LauncherIconSource $icoAsset
            $icoOk = ($null -ne $loadedIcon) -and ($loadedIcon.PixelWidth -ge 16)
            $icoMissingNull = ($null -eq (Get-LauncherIconSource (Join-Path $tmp 'missing-icon.ico')))
            $corruptIcoPath = Join-Path $tmp 'corrupt-icon.ico'
            [IO.File]::WriteAllText($corruptIcoPath, 'not an ico file')
            $icoCorruptNull = ($null -eq (Get-LauncherIconSource $corruptIcoPath))
        } catch { $icoOk = $false }
        & $check ($icoOk -and $icoMissingNull -and $icoCorruptNull) 'Get-LauncherIconSource loads assets\xiaohu.ico and falls back silently on missing or corrupt files'

        $cwpDir = Join-Path $tmp 'cwp-ini'
        New-Item -ItemType Directory -Force -Path $cwpDir | Out-Null
        Write-LauncherIni $cwpDir @{ mode = '3' }
        & $check ((Get-SavedCloseWhilePlaying $cwpDir) -eq $true) 'Close the launcher while playing defaults to ON when unset in launcher.ini'
        $null = Set-SavedCloseWhilePlaying $cwpDir $false
        $cwpIniOff = Read-LauncherIni $cwpDir
        & $check ((Get-SavedCloseWhilePlaying $cwpDir) -eq $false -and $cwpIniOff['mode'] -eq '3') 'Close the launcher while playing saves OFF to launcher.ini while preserving mode'
        $null = Set-SavedCloseWhilePlaying $cwpDir $true
        & $check ((Get-SavedCloseWhilePlaying $cwpDir) -eq $true) 'Close the launcher while playing saves ON to launcher.ini'

        # Watch state machine: CloseWhilePlaying = ON vs OFF paths.
        $stStartOn = Resolve-GameWatchStep -CloseWhilePlaying $true -GameRunning $false -GameWindowReady $false -CmdAlive $true -GameSeen $false
        $stNoWinOn = Resolve-GameWatchStep -CloseWhilePlaying $true -GameRunning $true -GameWindowReady $false -CmdAlive $true -GameSeen $false
        $stWinUpOn = Resolve-GameWatchStep -CloseWhilePlaying $true -GameRunning $true -GameWindowReady $true -CmdAlive $true -GameSeen $true
        $stEarlyFailOn = Resolve-GameWatchStep -CloseWhilePlaying $true -GameRunning $false -GameWindowReady $false -CmdAlive $false -GameSeen $false
        & $check ($stStartOn.Action -eq 'starting' -and $stNoWinOn.Action -eq 'running' -and $stWinUpOn.Action -eq 'close' -and $stEarlyFailOn.Action -eq 'restore') 'Close-while-playing ON waits for game window, closes once window is up, and restores if startup fails early'

        $stWinUpOff = Resolve-GameWatchStep -CloseWhilePlaying $false -GameRunning $true -GameWindowReady $true -CmdAlive $true -GameSeen $true
        $stGraceOff = Resolve-GameWatchStep -CloseWhilePlaying $false -GameRunning $false -GameWindowReady $false -CmdAlive $false -GameSeen $true -IdleSeconds 10.0
        $stRestOff = Resolve-GameWatchStep -CloseWhilePlaying $false -GameRunning $false -GameWindowReady $false -CmdAlive $false -GameSeen $true -IdleSeconds 26.0
        & $check ($stWinUpOff.Action -eq 'running' -and $stGraceOff.Action -eq 'grace' -and $stRestOff.Action -eq 'restore') 'Close-while-playing OFF stays open while playing, honors F1 restart grace, and restores on exit'

        $winReadyZero = Test-GameWindowReady @([pscustomobject]@{ MainWindowHandle = [IntPtr]::Zero })
        $winReadyLive = Test-GameWindowReady @([pscustomobject]@{ MainWindowHandle = [IntPtr]0x1234 })
        & $check ((-not $winReadyZero) -and $winReadyLive) 'Test-GameWindowReady distinguishes zero vs non-zero MainWindowHandle'

        # Last-run summary parsing: last-run.txt (normal & crash), log-tail fallback, and empty logs dir.
        $lrRoot = Join-Path $tmp 'last-run-test'
        $lrLogs = Join-Path $lrRoot 'victory\logs'
        New-Item -ItemType Directory -Force -Path $lrLogs | Out-Null
        $lrEmpty = Read-LastRunSummary -LocalAppData $lrRoot
        & $check ($null -eq $lrEmpty) 'Read-LastRunSummary returns null when no run logs exist'
        [IO.File]::WriteAllText((Join-Path $lrLogs 'victory-nvidia-test.log'), "start`r`n# xiaohu exit code: 3`r`n")
        $lrFromLog = Read-LastRunSummary -LocalAppData $lrRoot
        & $check ($null -ne $lrFromLog -and $lrFromLog.Kind -eq 'crash' -and $lrFromLog.ExitCode -eq 3 -and $lrFromLog.Title -like '*crashed with code 3*') 'Read-LastRunSummary falls back to run log exit code when last-run.txt is absent'
        [IO.File]::WriteAllText((Join-Path $lrLogs 'last-run.txt'), "exit_code=0`r`nended_utc=2026-12-09T17:00:00Z`r`nlog=victory-nvidia-test.log`r`n")
        $lrNormal = Read-LastRunSummary -LocalAppData $lrRoot
        & $check ($null -ne $lrNormal -and $lrNormal.Kind -eq 'ok' -and $lrNormal.ExitCode -eq 0 -and $lrNormal.Title -like '*ended normally*') 'Read-LastRunSummary reports normal exit from last-run.txt'
        [IO.File]::WriteAllText((Join-Path $lrLogs 'last-run.txt'), "exit_code=-1073741819`r`nended_utc=2026-12-09T17:05:00Z`r`nlog=victory-nvidia-test.log`r`n")
        $lrCrash = Read-LastRunSummary -LocalAppData $lrRoot
        & $check ($null -ne $lrCrash -and $lrCrash.Kind -eq 'crash' -and $lrCrash.ExitCode -eq -1073741819 -and $lrCrash.Title -like '*0xC0000005*') 'Read-LastRunSummary formats negative Win32 crash exit code with hex'

        # 10. Mods management (all under $tmp with injected folder roots; never touches owner folders or %LOCALAPPDATA%).
        $modsSandbox = Join-Path $tmp 'mods-sandbox'
        $fakeRepo = Join-Path $modsSandbox 'release'
        $fakeExe = Join-Path $fakeRepo 'target\release\victory.exe'
        $fakeLocal = Join-Path $modsSandbox 'localappdata'
        $fTargetMods = Join-Path $fakeRepo 'target\mods'
        $fExeMods = Join-Path $fakeRepo 'target\release\mods'
        $fReleaseMods = Join-Path $fakeRepo 'mods'
        $fVicMods = Join-Path $fakeLocal 'victory\mods'
        $fXiaoMods = Join-Path $fakeLocal 'xiaohu\mods'
        foreach ($d in @($fTargetMods, $fExeMods, $fReleaseMods, $fVicMods, $fXiaoMods)) {
            New-Item -ItemType Directory -Force -Path $d | Out-Null
        }
        [IO.File]::WriteAllText((Join-Path $fTargetMods 'shared_mod.asi'), 'fake-target-copy')
        [IO.File]::WriteAllText((Join-Path $fReleaseMods 'shared_mod.asi'), 'fake-release-shadowed')
        [IO.File]::WriteAllText((Join-Path $fReleaseMods 'sample_hud.dll'), 'fake-hud-bytes')
        [IO.File]::WriteAllText((Join-Path $fVicMods 'paused_plugin.asi.off'), 'fake-off-bytes')
        [IO.File]::WriteAllText((Join-Path $fXiaoMods 'extra_helper.dll'), 'fake-extra-bytes')
        # Subfolder files must be ignored (top-level only, matching mods.rs).
        New-Item -ItemType Directory -Force -Path (Join-Path $fReleaseMods 'nested') | Out-Null
        [IO.File]::WriteAllText((Join-Path $fReleaseMods 'nested\ignored_nested.dll'), 'nested')

        $searchFolders = @(Get-ModSearchFolders -RepoRoot $fakeRepo -ExePath $fakeExe -LocalAppData $fakeLocal)
        & $check ($searchFolders.Count -eq 5 -and $searchFolders[0].Path -ieq $fTargetMods -and $searchFolders[1].Path -ieq $fExeMods -and $searchFolders[2].Path -ieq $fReleaseMods -and $searchFolders[3].Path -ieq $fVicMods -and $searchFolders[4].Path -ieq $fXiaoMods) 'mods search folders match mods.rs exact 5-folder priority order'

        $modList = @(Get-ModEntries $searchFolders)
        $mTargetShared = $modList | Where-Object { $_.FileName -eq 'shared_mod.asi' -and $_.FolderPath -ieq $fTargetMods } | Select-Object -First 1
        $mRelShared = $modList | Where-Object { $_.FileName -eq 'shared_mod.asi' -and $_.FolderPath -ieq $fReleaseMods } | Select-Object -First 1
        $mPaused = $modList | Where-Object { $_.FileName -eq 'paused_plugin.asi.off' } | Select-Object -First 1
        $mNested = $modList | Where-Object { $_.FileName -eq 'ignored_nested.dll' } | Select-Object -First 1
        & $check ($modList.Count -eq 5 -and $mTargetShared.State -eq 'on' -and $mRelShared.State -eq 'shadowed' -and $mRelShared.ShadowedBy -eq 'target\mods' -and $mPaused.State -eq 'off' -and $null -eq $mNested) 'mods list across all folders marks shadowed file, off file, and ignores subfolders'

        # Off/on rename round trip (X.dll -> X.dll.off -> X.dll).
        $hudPath = Join-Path $fReleaseMods 'sample_hud.dll'
        $offRes = Set-ModFileEnabled $hudPath $false
        $hudOffPath = Join-Path $fReleaseMods 'sample_hud.dll.off'
        $onRes = Set-ModFileEnabled $hudOffPath $true
        & $check ($offRes.Ok -and $offRes.NewPath -ieq $hudOffPath -and $onRes.Ok -and $onRes.NewPath -ieq $hudPath -and (Test-Path -LiteralPath $hudPath -PathType Leaf) -and (-not (Test-Path -LiteralPath $hudOffPath))) 'mod switch off/on round trip renames .dll to .dll.off and back'

        # Remove moves ONLY that file to mods\removed-<date>\, never deletes, leaves sibling files untouched.
        $siblingCfg = Join-Path $fReleaseMods 'sample_hud.ini'
        [IO.File]::WriteAllText($siblingCfg, 'keep=1')
        $remRes = Remove-ModFile $hudPath '2026-12-08'
        $expectedMoved = Join-Path $fReleaseMods 'removed-2026-12-08\sample_hud.dll'
        & $check ($remRes.Ok -and $remRes.MovedTo -ieq $expectedMoved -and (Test-Path -LiteralPath $expectedMoved -PathType Leaf) -and (-not (Test-Path -LiteralPath $hudPath)) -and (Test-Path -LiteralPath $siblingCfg -PathType Leaf)) 'remove mod moves only that file to mods\removed-<date> without deleting or touching siblings'

        # Zip install tests (created in $tmp with System.IO.Compression).
        Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
        $newTestZip = {
            param([string]$ZipPath, [hashtable]$Entries)
            if (Test-Path -LiteralPath $ZipPath) { Remove-Item -LiteralPath $ZipPath -Force }
            $za = [System.IO.Compression.ZipFile]::Open($ZipPath, [System.IO.Compression.ZipArchiveMode]::Create)
            try {
                foreach ($k in $Entries.Keys) {
                    $ze = $za.CreateEntry($k)
                    $sw = New-Object IO.StreamWriter($ze.Open(), (New-Object Text.UTF8Encoding($false)))
                    try { $sw.Write($Entries[$k]) } finally { $sw.Dispose() }
                }
            } finally { $za.Dispose() }
        }

        # Add from zip with mods\ and bin\ (bin ignored, script ignored, mods\ content + subfolder installed).
        $zipTarget = Join-Path $modsSandbox 'install-target\mods'
        $zipModsBin = Join-Path $modsSandbox 'with-mods-and-bin.zip'
        & $newTestZip $zipModsBin @{
            'mods/example_mod.asi'         = 'mod-v1'
            'mods/example_data/config.ini' = 'opt=1'
            'bin/proxy.dll'                = 'must-not-install'
            'install.bat'                  = 'echo never-run'
        }
        $instRes1 = Install-ModFromPath -SourcePath $zipModsBin -TargetModsDir $zipTarget -DateStamp '2026-12-08'
        & $check ($instRes1.Ok -and (Test-Path -LiteralPath (Join-Path $zipTarget 'example_mod.asi') -PathType Leaf) -and (Test-Path -LiteralPath (Join-Path $zipTarget 'example_data\config.ini') -PathType Leaf) -and (-not (Test-Path -LiteralPath (Join-Path $zipTarget 'bin'))) -and (-not (Test-Path -LiteralPath (Join-Path $zipTarget 'proxy.dll'))) -and (-not (Test-Path -LiteralPath (Join-Path $zipTarget 'install.bat')))) 'install from zip with mods\ and bin\ installs mods content and ignores bin\ and scripts'

        # Re-installing over an existing file keeps the old file in mods\replaced-<date>\.
        $zipModsV2 = Join-Path $modsSandbox 'with-mods-v2.zip'
        & $newTestZip $zipModsV2 @{ 'mods/example_mod.asi' = 'mod-v2' }
        $instRes2 = Install-ModFromPath -SourcePath $zipModsV2 -TargetModsDir $zipTarget -DateStamp '2026-12-08'
        $repOld = Join-Path $zipTarget 'replaced-2026-12-08\example_mod.asi'
        & $check ($instRes2.Ok -and (Test-Path -LiteralPath $repOld -PathType Leaf) -and ([IO.File]::ReadAllText($repOld) -eq 'mod-v1') -and ([IO.File]::ReadAllText((Join-Path $zipTarget 'example_mod.asi')) -eq 'mod-v2')) 're-installing an existing mod moves the old file into mods\replaced-<date>\ before writing the new one'

        # Add from zip without top-level mods\ folder (top-level .asi + sibling folder installed, bin\ & top-level script skipped).
        $zipFlat = Join-Path $modsSandbox 'flat-mod.zip'
        & $newTestZip $zipFlat @{
            'flat_tool.dll'      = 'flat-dll'
            'flat_cfg/prefs.ini' = 'a=b'
            'bin/ignored.dll'    = 'nope'
            'setup.ps1'          = 'nope'
        }
        $flatTarget = Join-Path $modsSandbox 'install-flat\mods'
        $instFlat = Install-ModFromPath -SourcePath $zipFlat -TargetModsDir $flatTarget -DateStamp '2026-12-08'
        & $check ($instFlat.Ok -and (Test-Path -LiteralPath (Join-Path $flatTarget 'flat_tool.dll') -PathType Leaf) -and (Test-Path -LiteralPath (Join-Path $flatTarget 'flat_cfg\prefs.ini') -PathType Leaf) -and (-not (Test-Path -LiteralPath (Join-Path $flatTarget 'bin'))) -and (-not (Test-Path -LiteralPath (Join-Path $flatTarget 'setup.ps1')))) 'install from flat zip installs top-level .dll/.asi and sibling folders while skipping bin\ and scripts'

        # Zip path traversal, absolute paths, and drive letters must all be refused with zero files extracted.
        $badZips = @(
            @{ Name = 'trav-dotdot.zip'; Entry = '../escape.dll' },
            @{ Name = 'trav-nested.zip'; Entry = 'mods/../../escape.dll' },
            @{ Name = 'trav-abs-fwd.zip'; Entry = '/Windows/escape.dll' },
            @{ Name = 'trav-abs-back.zip'; Entry = '\Windows\escape.dll' },
            @{ Name = 'trav-drive.zip'; Entry = 'C:\escape.dll' },
            @{ Name = 'trav-drive-rel.zip'; Entry = 'C:escape.dll' }
        )
        $allTravRefused = $true
        $travTarget = Join-Path $modsSandbox 'trav-target\mods'
        foreach ($bz in $badZips) {
            $zp = Join-Path $modsSandbox $bz.Name
            & $newTestZip $zp @{ 'mods/good.asi' = 'ok'; $bz.Entry = 'bad' }
            $tr = Install-ModFromPath -SourcePath $zp -TargetModsDir $travTarget -DateStamp '2026-12-08'
            if ($tr.Ok -or (Test-Path -LiteralPath $travTarget)) { $allTravRefused = $false }
        }
        & $check $allTravRefused "zip traversal, absolute paths, and drive letters are all refused with zero files extracted ($($badZips.Count) cases)"

        # Master switch "Load mods" produces XIAOHU_NO_MODS=1 when off and clears it when on; play-foxhound Join-Settings passes it through.
        $modsSetPath = Join-Path $modsSandbox $SettingsName
        & $check (Get-LoadModsEnabled $modsSetPath) 'Load mods master switch is on by default when victory-settings.txt is absent'
        Set-LoadModsEnabled $modsSetPath $false
        $offLines = [IO.File]::ReadAllLines($modsSetPath)
        $isOffNow = (-not (Get-LoadModsEnabled $modsSetPath)) -and ($offLines -ccontains 'XIAOHU_NO_MODS=1')
        Set-LoadModsEnabled $modsSetPath $true
        $isBackOn = (Get-LoadModsEnabled $modsSetPath)
        & $check ($isOffNow -and $isBackOn) 'Load mods master switch writes XIAOHU_NO_MODS=1 when off and clears it when switched back on'

        # Mod load failure log parser (plain words for 126, 193, 5).
        $failLogPath = Join-Path $modsSandbox 'fake-mod-fail.log'
        $failLogLines = @(
            '2026-12-08T04:00:01Z  WARN xiaohu::mods: mod_name=missing_dep path=E:\Fake\mods\missing_dep.asi error=126 mod failed to load',
            '2026-12-08T04:00:01Z  WARN xiaohu::mods: mod failed to load mod_name=wrong_arch path=E:\Fake\mods\wrong_arch.dll error=193',
            '2026-12-08T04:00:01Z  WARN xiaohu::mods: mod_name=blocked_one path=E:\Fake\mods\blocked_one.dll error=5 mod failed to load'
        )
        [IO.File]::WriteAllLines($failLogPath, $failLogLines, (New-Object Text.UTF8Encoding($false)))
        $parsedFails = Read-ModFailuresFromLog $failLogPath
        $f126 = $parsedFails.Failures | Where-Object { $_.ErrorCode -eq 126 } | Select-Object -First 1
        $f193 = $parsedFails.Failures | Where-Object { $_.ErrorCode -eq 193 } | Select-Object -First 1
        $f5 = $parsedFails.Failures | Where-Object { $_.ErrorCode -eq 5 } | Select-Object -First 1
        & $check ($parsedFails.Failures.Count -eq 3 -and $f126.FileName -eq 'missing_dep.asi' -and $f126.Explanation -like '*missing*' -and $f193.FileName -eq 'wrong_arch.dll' -and $f193.Explanation -like '*64-bit*' -and $f5.FileName -eq 'blocked_one.dll' -and $f5.Explanation -like '*antivirus*') 'mod load failure log parser extracts file names and plain-English explanations for errors 126, 193, and 5'
        # A file the virus scanner blocks (225) or has taken away (226): said as that, in every language.
        [IO.File]::WriteAllLines($failLogPath, @('2026-12-08T04:00:01Z  WARN victory::mods: mod failed to load mod_name=held path=E:\Fake\mods\held.asi error=225'), (New-Object Text.UTF8Encoding($false)))
        $held = @((Read-ModFailuresFromLog $failLogPath).Failures)
        $virusBad = @(foreach ($tag in $SupportedLocales) {
                $own = [string](([IO.File]::ReadAllText((Join-Path $repo "locales\$tag.json"), [Text.Encoding]::UTF8) | ConvertFrom-Json).messages.'launcher.mods.virus')
                foreach ($code in 225, 226) {
                    if (-not $own.Contains('{0}') -or (Format-ModLoadError $code (Read-LocaleCatalog $repo $tag).Messages) -cne $own.Replace('{0}', "$code")) { "${tag}:$code" }
                }
            })
        $virusOwn = @((Read-LocaleCatalog $repo 'en').Messages['launcher.mods.virus'])[0]
        & $check ($held.Count -eq 1 -and $held[0].FileName -eq 'held.asi' -and $held[0].Explanation -like 'Windows error 225: the virus scanner*' -and $virusBad.Count -eq 0 -and $ModVirusEnglish -ceq $virusOwn) "a mod the virus scanner blocks (errors 225, 226) is told as that in $($SupportedLocales.Count) languages$(if ($virusBad) { ": not $($virusBad -join ', ')" })"

        # 11. Off-screen snapshot mode check (hidden, no window): writes non-empty valid PNGs and never touches its settings file.
        $snapDir = Join-Path $tmp 'snap-out'
        $snapSettings = Join-Path $tmp 'snap-victory-settings.txt'
        $snapSeed = "# snapshot read-only check`r`nVICTORY_HW_RT=1`r`nVICTORY_MENU_DLSS=ultraperformance`r`nVICTORY_CUSTOM_RO=77`r`n"
        [IO.File]::WriteAllText($snapSettings, $snapSeed, (New-Object Text.UTF8Encoding($false)))
        $snapHashBefore = (Get-FileHash -LiteralPath $snapSettings).Hash
        $snapTickBefore = (Get-Item -LiteralPath $snapSettings).LastWriteTimeUtc.Ticks

        $snapExeArg = ''
        $resolvedExe = if ($SnapshotExe -and (Test-Path -LiteralPath $SnapshotExe -PathType Leaf)) { $SnapshotExe } else { Resolve-VictoryExePath $repo }
        $snapFixtureArg = ''
        if ($SchemaFixture -and (Test-Path -LiteralPath $SchemaFixture -PathType Leaf)) {
            $snapFixtureArg = $SchemaFixture
        } elseif (-not $resolvedExe) {
            $snapFixtureArg = Join-Path $tmp 'snap-schema.json'
            [IO.File]::WriteAllText($snapFixtureArg, $fixtureJson, (New-Object Text.UTF8Encoding($false)))
        } else {
            $snapExeArg = $resolvedExe
        }

        $selfExe = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
        $argParts = @(
            '-NoProfile', '-ExecutionPolicy', 'Bypass', '-STA',
            '-File', "`"$PSCommandPath`"",
            '-Snapshot', "`"$snapDir`"",
            '-SnapshotScale', '1.0',
            '-SnapshotLang', 'en',
            '-SnapshotSettings', "`"$snapSettings`"",
            '-SnapshotModsRoot', "`"$fakeRepo`"",
            '-SnapshotLog', "`"$failLogPath`""
        )
        if ($snapExeArg) { $argParts += @('-SnapshotExe', "`"$snapExeArg`"") }
        if ($snapFixtureArg) { $argParts += @('-SchemaFixture', "`"$snapFixtureArg`"") }

        $psi = New-Object Diagnostics.ProcessStartInfo($selfExe, ($argParts -join ' '))
        $psi.WorkingDirectory = $repo
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $proc = [Diagnostics.Process]::Start($psi)
        $snapOutTask = $proc.StandardOutput.ReadToEndAsync()
        $snapErrTask = $proc.StandardError.ReadToEndAsync()
        $snapDone = $proc.WaitForExit(90000)
        if (-not $snapDone) { try { $proc.Kill() } catch { } }
        $snapExit = if ($snapDone) { $proc.ExitCode } else { -1 }
        $expectedPngs = @('tab-play.png', 'tab-system.png', 'dialog-prebuild-choice.png', 'dialog-prebuild-progress.png', 'tab-saves.png', 'tab-mods.png', 'tab-report.png', 'tab-help.png', 'settings-xiaohu.png', 'settings-picture.png', 'settings-untested.png', 'settings-advanced.png', 'settings-dropdown-popup.png')
        $goodPngs = 0
        foreach ($fn in $expectedPngs) {
            $fp = Join-Path $snapDir $fn
            if (Test-Path -LiteralPath $fp -PathType Leaf) {
                $fi = Get-Item -LiteralPath $fp
                if ($fi.Length -gt 4000) {
                    $hdr = [IO.File]::ReadAllBytes($fp)
                    if ($hdr.Length -ge 8 -and $hdr[0] -eq 0x89 -and $hdr[1] -eq 0x50 -and $hdr[2] -eq 0x4E -and $hdr[3] -eq 0x47) {
                        $goodPngs++
                    }
                }
            }
        }
        $snapHashAfter = (Get-FileHash -LiteralPath $snapSettings).Hash
        $snapTickAfter = (Get-Item -LiteralPath $snapSettings).LastWriteTimeUtc.Ticks
        & $check ($snapDone -and $snapExit -eq 0 -and $goodPngs -eq $expectedPngs.Count) "snapshot mode ran off-screen and wrote all $goodPngs/$($expectedPngs.Count) non-empty PNGs"
        & $check ($snapHashBefore -eq $snapHashAfter -and $snapTickBefore -eq $snapTickAfter) 'snapshot mode wrote nothing to the settings file it was given'

        # 11. NVIDIA driver advice pure check, launcher.ini dismissal, and script ASCII/AST.
        foreach ($sn in @('launch-checks.ps1', 'play-gta6-framegen.ps1', 'report.ps1')) {
            $spCheck = Join-Path $scripts $sn
            $spNonAscii = [IO.File]::ReadAllBytes($spCheck) | Where-Object { $_ -gt 127 } | Select-Object -First 1
            $spTok = $null; $spErr = $null
            $null = [System.Management.Automation.Language.Parser]::ParseFile($spCheck, [ref]$spTok, [ref]$spErr)
            & $check ($null -eq $spNonAscii -and $spErr.Count -eq 0) "$sn is ASCII only and parses cleanly ($($spErr.Count) errors)"
        }
        . (Join-Path $scripts 'launch-checks.ps1')
        & $check ($nvidiaMinDriverVersion -eq '621.47' -and $nvidiaDriverDownloadUrl -eq 'https://www.nvidia.com/Download/index.aspx') 'driver advice constants set to 621.47 and official NVIDIA download URL'

        $pWin = ConvertTo-NvidiaDriverVersion '32.0.16.1088'
        $pDot = ConvertTo-NvidiaDriverVersion '610.88'
        $pMinW = ConvertTo-NvidiaDriverVersion '32.0.16.2147'
        $pMinD = ConvertTo-NvidiaDriverVersion '621.47'
        $pNewW = ConvertTo-NvidiaDriverVersion '32.0.16.3210'
        $pBad1 = ConvertTo-NvidiaDriverVersion ''
        $pBad2 = ConvertTo-NvidiaDriverVersion 'unknown'
        $pBad3 = ConvertTo-NvidiaDriverVersion '32.0'
        & $check ($pWin.Text -eq '610.88' -and $pDot.Text -eq '610.88' -and $pWin.Value -eq $pDot.Value -and $pMinW.Text -eq '621.47' -and $pMinD.Text -eq '621.47' -and $pNewW.Text -eq '632.10' -and $null -eq $pBad1 -and $null -eq $pBad2 -and $null -eq $pBad3) 'ConvertTo-NvidiaDriverVersion parses both Windows (32.0.16.xxxx) and dotted (xxx.xx) forms and rejects unreadable strings'

        $wantWin10Notice = 'Your NVIDIA driver is 610.88. On Windows 10 drivers older than 621.47 cause flickering textures in this game. Please update your driver.'
        $wantWin10Report = 'Advice: NVIDIA driver 610.88 on Windows 10 is older than 621.47: update it (flickering textures)'
        $wantWin11Soft = 'NVIDIA driver 610.88: a newer one (621.47 or later) is recommended'

        $aW10OldDot = Get-NvidiaDriverAdvice 19045 'NVIDIA GeForce RTX 5080' '610.88'
        $aW10OldWin = Get-NvidiaDriverAdvice 19045 'NVIDIA GeForce RTX 5080' '32.0.16.1088'
        & $check ($aW10OldDot.Kind -eq 'ask' -and $aW10OldDot.NoticeText -ceq $wantWin10Notice -and $aW10OldDot.ReadinessLine -ceq $wantWin10Notice -and $aW10OldDot.ReportLine -ceq $wantWin10Report -and $aW10OldDot.DownloadUrl -ceq 'https://www.nvidia.com/Download/index.aspx') 'Windows 10 + NVIDIA 610.88 (dotted) -> ask with exact notice, readiness, report lines'
        & $check ($aW10OldWin.Kind -eq 'ask' -and $aW10OldWin.DriverVersion -eq '610.88' -and $aW10OldWin.NoticeText -ceq $wantWin10Notice -and $aW10OldWin.ReportLine -ceq $wantWin10Report) 'Windows 10 + NVIDIA 32.0.16.1088 (Windows form) -> ask with exact texts'

        $aW10EqDot = Get-NvidiaDriverAdvice 19045 'NVIDIA GeForce RTX 5080' '621.47'
        $aW10EqWin = Get-NvidiaDriverAdvice 19045 'NVIDIA GeForce RTX 5080' '32.0.16.2147'
        $aW10NewDot = Get-NvidiaDriverAdvice 19045 'NVIDIA GeForce RTX 5080' '632.10'
        $aW10NewWin = Get-NvidiaDriverAdvice 19045 'NVIDIA GeForce RTX 5080' '32.0.16.3210'
        & $check ($aW10EqDot.Kind -eq 'none' -and $aW10EqWin.Kind -eq 'none' -and -not $aW10EqDot.NoticeText -and -not $aW10EqDot.ReadinessLine -and -not $aW10EqDot.ReportLine) 'Windows 10 + NVIDIA 621.47 (dotted and Windows form) -> nothing'
        & $check ($aW10NewDot.Kind -eq 'none' -and $aW10NewWin.Kind -eq 'none' -and -not $aW10NewDot.NoticeText -and -not $aW10NewDot.ReadinessLine) 'Windows 10 + NVIDIA 632.10 (dotted and Windows form) -> nothing'

        $aW11Old = Get-NvidiaDriverAdvice 22631 'NVIDIA GeForce RTX 5080' '32.0.16.1088'
        $aW11Boundary = Get-NvidiaDriverAdvice 22000 'NVIDIA GeForce RTX 4070' '610.88'
        $aW11New = Get-NvidiaDriverAdvice 22631 'NVIDIA GeForce RTX 5080' '621.47'
        & $check ($aW11Old.Kind -eq 'soft' -and -not $aW11Old.NoticeText -and -not $aW11Old.ReportLine -and $aW11Old.ReadinessLine -ceq $wantWin11Soft -and $aW11Boundary.Kind -eq 'soft' -and $aW11New.Kind -eq 'none') 'Windows 11 + NVIDIA 610.88 -> soft readiness line only; 621.47 -> nothing'

        $aAmdW10 = Get-NvidiaDriverAdvice 19045 'AMD Radeon RX 7900 XTX' '32.0.16.1088'
        $aIntelW10 = Get-NvidiaDriverAdvice 19045 'Intel(R) Arc(TM) A770 Graphics' '32.0.16.1088'
        $aUnreadable = Get-NvidiaDriverAdvice 19045 'NVIDIA GeForce RTX 5080' 'not-a-version'
        $aEmpty = Get-NvidiaDriverAdvice 19045 'NVIDIA GeForce RTX 5080' ''
        & $check ($aAmdW10.Kind -eq 'none' -and $aIntelW10.Kind -eq 'none' -and -not $aAmdW10.ReadinessLine -and -not $aIntelW10.ReadinessLine) 'AMD and Intel on Windows 10 -> nothing'
        & $check ($aUnreadable.Kind -eq 'none' -and $aEmpty.Kind -eq 'none' -and -not $aUnreadable.ReadinessLine) 'unreadable or empty driver version -> nothing'

        # Format-LaunchChecks emits ReadinessLine for ask and soft, nothing for none.
        $baseRead = @{ RamMB = [int64]32768; CommitMB = [int64]65536; TotalCommitMB = [int64]65536; PageDrives = @(); DataDrive = ''; GameDrive = ''; FreeMB = @{}; Hags = 'on'; Cold = $false; OnBattery = $false; PowerSaver = $false; NvHeap = $null; DriverAdvice = $aW10OldWin }
        $chkAsk = @(Format-LaunchChecks $baseRead $true 16384 $false '')
        $baseRead.DriverAdvice = $aW11Old
        $chkSoft = @(Format-LaunchChecks $baseRead $true 16384 $false '')
        $baseRead.DriverAdvice = $aW10EqWin
        $chkNone = @(Format-LaunchChecks $baseRead $true 16384 $false '')
        & $check (($chkAsk -ccontains $wantWin10Notice) -and ($chkSoft -ccontains $wantWin11Soft) -and $chkNone.Count -eq 0) 'Format-LaunchChecks includes driver readiness line for Win10 ask and Win11 soft, none when up to date'

        # launcher.ini dismissal for the Windows 10 notice: persists per version and returns when driver changes.
        $drvIniDir = Join-Path $tmp 'driver-ini'
        New-Item -ItemType Directory -Force $drvIniDir | Out-Null
        Write-LauncherIni $drvIniDir @{ mode = '4' }
        $ini0 = Read-LauncherIni $drvIniDir
        & $check (-not (Test-DriverNoticeDismissed $ini0 '610.88')) 'driver notice not dismissed initially'
        $null = Set-DriverNoticeDismissed $drvIniDir '610.88' $true
        $ini1 = Read-LauncherIni $drvIniDir
        & $check ($ini1['mode'] -eq '4' -and (Test-DriverNoticeDismissed $ini1 '610.88') -and (-not (Test-DriverNoticeDismissed $ini1 '612.00'))) 'driver notice dismissal persists in launcher.ini (keeping mode) and re-appears when driver version changes'
        $null = Set-DriverNoticeDismissed $drvIniDir '610.88' $false
        $ini2 = Read-LauncherIni $drvIniDir
        & $check ($ini2['mode'] -eq '4' -and (-not (Test-DriverNoticeDismissed $ini2 '610.88'))) 'unchecking driver notice dismissal clears key in launcher.ini'

        # 12. Single-source VERSION, launcher badge (checkout vs release manifest), locale {version}, and no hard-coded v3.<digit> in scripts.
        $repoVer = Get-XiaohuVersion $repo
        & $check ($repoVer -match '^\d+\.\d+\.\d+$' -and $script:XiaohuVersion -eq $repoVer -and $script:XiaohuBrand -eq "Xiaohu v$repoVer" -and $script:LauncherTitle -eq "Xiaohu v$repoVer Launcher") "root VERSION ($repoVer) drives brand and launcher title"

        $verTmp = Join-Path $tmp 'version-cases'
        $coDir = Join-Path $verTmp 'checkout'
        $relDir = Join-Path $verTmp 'release'
        $plainDir = Join-Path $verTmp 'plain'
        $emptyDir = Join-Path $verTmp 'empty'
        New-Item -ItemType Directory -Force $coDir, (Join-Path $relDir 'RELEASE'), $plainDir, $emptyDir | Out-Null
        [IO.File]::WriteAllText((Join-Path $coDir 'VERSION'), "9.8.7`n", (New-Object Text.UTF8Encoding($false)))
        [IO.File]::WriteAllText((Join-Path $relDir 'VERSION'), "9.8.7`n", (New-Object Text.UTF8Encoding($false)))
        [IO.File]::WriteAllText((Join-Path $relDir 'RELEASE\MANIFEST.txt'), "# Xiaohu v9.8.7 (08 Dec 2026)`n# source: commit 1234567`n", (New-Object Text.UTF8Encoding($false)))
        [IO.File]::WriteAllText((Join-Path $plainDir 'VERSION'), "9.8.7`n", (New-Object Text.UTF8Encoding($false)))
        $bCo = Get-XiaohuBadgeText $coDir 'safe-v2.4-10-gabcdef'
        $bRel = Get-XiaohuBadgeText $relDir
        $bPlain = Get-XiaohuBadgeText $plainDir
        $bEmpty = Get-XiaohuBadgeText $emptyDir
        & $check ($bCo -eq 'Xiaohu v9.8.7 (safe-v2.4-10-gabcdef)' -and $bRel -eq 'Xiaohu v9.8.7 (08 Dec 2026)' -and $bPlain -eq 'Xiaohu v9.8.7' -and $bEmpty -eq 'Xiaohu') "launcher badge formats checkout ($bCo), release manifest ($bRel), plain ($bPlain), and missing VERSION ($bEmpty)"

        $locExpanded = Resolve-LocaleText @{ 'menu.page_about.xiaohu' = 'Xiaohu v{version} - Test.' } 'menu.page_about.xiaohu' ''
        & $check ($locExpanded -eq "Xiaohu v$repoVer - Test.") "Resolve-LocaleText substitutes {version} -> $repoVer"

        $hardcoded = @(Find-HardcodedScriptVersions $repo)
        & $check ($hardcoded.Count -eq 0) "no hard-coded v3.<digit> version strings in scripts or root .cmd files$(if ($hardcoded.Count) { ": $($hardcoded -join '; ')" })"

        # 13. Automatic updater (version compare, 24h throttle, offline/mocked HTTP, manifest keep-list, Ed25519 signature verify & refusal, game-running guard) + last-run FPS.
        $cmpNewer = Compare-UpdateVersion '9.1.7' 'v9.1.8'
        $cmpMinor = Compare-UpdateVersion '9.1.7' 'v9.2.0'
        $cmpMajor = Compare-UpdateVersion '9.1.7' '10.0.0'
        $cmpEqual = Compare-UpdateVersion '9.1.7' 'v9.1.7'
        $cmpOlder = Compare-UpdateVersion '9.1.7' 'v9.1.6'
        $cmpPre = Compare-UpdateVersion '9.2.0-rc1' 'v9.2.0'
        $cmpBad = Compare-UpdateVersion '9.1.7' 'not-a-tag'
        & $check ($cmpNewer -eq 1 -and $cmpMinor -eq 1 -and $cmpMajor -eq 1 -and $cmpEqual -eq 0 -and $cmpOlder -eq -1 -and $cmpPre -eq 1 -and $null -eq $cmpBad) 'updater version compare handles patch/minor/major/equal/older/prerelease/invalid tags'

        $updIniDir = Join-Path $tmp 'upd-ini'
        New-Item -ItemType Directory -Force -Path $updIniDir | Out-Null
        Write-LauncherIni $updIniDir @{ mode = '5' }
        $tNow = [DateTime]::SpecifyKind([DateTime]::new(2026, 12, 9, 18, 0, 0), [DateTimeKind]::Utc)
        & $check (Test-ShouldAutoCheckUpdate (Read-LauncherIni $updIniDir) $tNow) 'auto-update check runs when launcher.ini has no prior timestamp'
        $null = Set-LastUpdateCheckUtc $updIniDir $tNow.AddHours(-3)
        $uIni1 = Read-LauncherIni $updIniDir
        & $check ($uIni1['mode'] -eq '5' -and (-not (Test-ShouldAutoCheckUpdate $uIni1 $tNow))) 'auto-update check skips within 24 hours and preserves launcher.ini mode'
        $null = Set-LastUpdateCheckUtc $updIniDir $tNow.AddHours(-25)
        & $check (Test-ShouldAutoCheckUpdate (Read-LauncherIni $updIniDir) $tNow) 'auto-update check runs again after 24 hours'

        # Mocked HTTP: generic User-Agent only, newer release banner, up-to-date, and offline/no-network path.
        $capturedHeaders = $null
        $mockNewer = {
            param($url, $headers, $timeoutMs)
            $script:TestCapturedHeaders = $headers
            $json = @{
                tag_name   = 'v9.2.0'
                draft      = $false
                prerelease = $false
                html_url   = 'https://github.com/example/xiaohu/releases/tag/v9.2.0'
                assets     = @(
                    @{ name = 'Xiaohu-Victory-Nvidia-v9.2.0.zip'; size = 123456; browser_download_url = 'https://example.invalid/Xiaohu-Victory-Nvidia-v9.2.0.zip' }
                    @{ name = 'Xiaohu-Victory-Nvidia-v9.2.0.zip.sig'; size = 512; browser_download_url = 'https://example.invalid/Xiaohu-Victory-Nvidia-v9.2.0.zip.sig' }
                )
            } | ConvertTo-Json -Depth 5
            return @{ Ok = $true; StatusCode = 200; Body = $json; Offline = $false; Error = '' }
        }
        $script:TestCapturedHeaders = $null
        $chkNew = Invoke-CheckReleaseUpdate -LocalVersion '9.1.7' -ApiUrl 'https://example.invalid/latest' -HttpGet $mockNewer
        $ua = if ($script:TestCapturedHeaders) { [string]$script:TestCapturedHeaders['User-Agent'] } else { '' }
        & $check ($chkNew.Ok -and $chkNew.HasUpdate -and $chkNew.RemoteVersion -eq '9.2.0' -and $chkNew.BannerText -eq 'Xiaohu v9.2.0 is out' -and $chkNew.HasAssets -and $chkNew.NotesUrl -eq 'https://github.com/example/xiaohu/releases/tag/v9.2.0') 'mocked newer release produces banner text, release notes link, and zip+sig assets'
        & $check ($ua -ceq 'Xiaohu-Launcher' -and $ua -notmatch [regex]::Escape($env:USERNAME) -and $ua -notmatch [regex]::Escape($env:COMPUTERNAME)) "update request uses generic User-Agent ($ua) with no user or PC info"

        $chkSame = Invoke-CheckReleaseUpdate -LocalVersion '9.2.0' -ApiUrl 'https://example.invalid/latest' -HttpGet $mockNewer
        & $check ($chkSame.Ok -and (-not $chkSame.HasUpdate) -and $chkSame.UpToDate) 'mocked equal release reports up to date'

        $mockOffline = {
            param($url, $headers, $timeoutMs)
            return @{ Ok = $false; StatusCode = 0; Body = ''; Offline = $true; Error = 'Offline or unable to reach GitHub. Check your internet connection and try again.' }
        }
        $chkOff = Invoke-CheckReleaseUpdate -LocalVersion '9.1.7' -ApiUrl 'https://example.invalid/latest' -HttpGet $mockOffline
        & $check ((-not $chkOff.Ok) -and $chkOff.Offline -and (-not $chkOff.HasUpdate) -and $chkOff.Error -like '*Offline*') 'no-network/offline path returns clear offline error without crashing'

        # End-to-end signed release update test using an ephemeral Ed25519 key via ssh-keygen:
        # verifies manifest-based keep list, user-data preservation, deferred launcher swap helper,
        # signature-failure refusal (tampered zip, wrong key, missing pubkey), and game-running refusal.
        $kgPath = Get-SshKeygenPath
        & $check ([bool]$kgPath) "Windows ssh-keygen found for Ed25519 verification ($kgPath)"
        if ($kgPath) {
            $updRoot = Join-Path $tmp 'upd-e2e'
            $keyDir = Join-Path $updRoot 'keys'
            $pkgSrc = Join-Path $updRoot 'pkg\Xiaohu-Victory-Nvidia-v9.2.0'
            $instDir = Join-Path $updRoot 'install'
            New-Item -ItemType Directory -Force -Path $keyDir, (Join-Path $pkgSrc 'target\release'), (Join-Path $pkgSrc 'scripts'), (Join-Path $pkgSrc 'RELEASE'), (Join-Path $instDir 'target\release'), (Join-Path $instDir 'scripts'), (Join-Path $instDir 'RELEASE') | Out-Null

            $goodKey = Join-Path $keyDir 'good_ed25519'
            $badKey = Join-Path $keyDir 'bad_ed25519'
            $runKg = {
                param([string]$KgArgs)
                $psiKg = New-Object Diagnostics.ProcessStartInfo($kgPath, $KgArgs)
                $psiKg.UseShellExecute = $false; $psiKg.CreateNoWindow = $true
                $psiKg.RedirectStandardOutput = $true; $psiKg.RedirectStandardError = $true
                $pKg = [Diagnostics.Process]::Start($psiKg)
                $null = $pKg.StandardOutput.ReadToEnd(); $null = $pKg.StandardError.ReadToEnd()
                [void]$pKg.WaitForExit(30000)
            }
            & $runKg "-q -t ed25519 -N `"`" -C `"test-good`" -f `"$goodKey`""
            & $runKg "-q -t ed25519 -N `"`" -C `"test-bad`" -f `"$badKey`""
            Copy-Item -LiteralPath "$goodKey.pub" -Destination (Join-Path $instDir 'RELEASE\release-key.pub') -Force

            # Seed existing install with program files + ALL protected user data + an unknown non-manifest user file.
            [IO.File]::WriteAllText((Join-Path $instDir 'VERSION'), "9.1.7`n", (New-Object Text.UTF8Encoding($false)))
            [IO.File]::WriteAllText((Join-Path $instDir 'target\release\victory.exe'), 'OLD_EXE_BYTES', (New-Object Text.UTF8Encoding($false)))
            [IO.File]::WriteAllText((Join-Path $instDir 'scripts\launcher-gui.ps1'), 'OLD_LAUNCHER', (New-Object Text.UTF8Encoding($false)))
            [IO.File]::WriteAllText((Join-Path $instDir 'Xiaohu-Launcher.cmd'), 'OLD_CMD', (New-Object Text.UTF8Encoding($false)))
            $keepFixtures = @{
                'victory-settings.txt'                 = "VICTORY_HW_RT=1`r`n"
                'launcher.ini'                         = "mode=5`r`n"
                'controls.ini'                         = "invert_y=1`r`n"
                'saves\slot1.bin'                      = 'MY_SAVE_DATA'
                'mods\cool_mod.asi'                    = 'MY_MOD_BYTES'
                'cache\pipelines\pipe1.bin'            = 'MY_PIPELINE_CACHE'
                'nvidia-sdk\Streamline\nvngx_dlss.dll' = 'MY_DLSS_DLL'
                'nvidia-sdk\DLSS5\nvngx_dlssnr.dll'    = 'MY_DLSS5_DLL'
                'fsr\ffx_fsr3.dll'                     = 'MY_FSR_DLL'
                'xess\libxess.dll'                     = 'MY_XESS_DLL'
                'logs\run-1.log'                       = 'MY_LOG_DATA'
                'my-custom-notes.txt'                  = 'NOT_IN_MANIFEST_MUST_STAY'
            }
            foreach ($kf in $keepFixtures.Keys) {
                $fp = Join-Path $instDir $kf
                $fpDir = Split-Path -Parent $fp
                if ($fpDir) { New-Item -ItemType Directory -Force -Path $fpDir | Out-Null }
                [IO.File]::WriteAllText($fp, $keepFixtures[$kf], (New-Object Text.UTF8Encoding($false)))
            }

            # Build new v9.2.0 release payload (including an attempted protected path in MANIFEST to verify guard too!).
            [IO.File]::WriteAllText((Join-Path $pkgSrc 'VERSION'), "9.2.0`n", (New-Object Text.UTF8Encoding($false)))
            [IO.File]::WriteAllText((Join-Path $pkgSrc 'target\release\victory.exe'), 'NEW_EXE_920', (New-Object Text.UTF8Encoding($false)))
            [IO.File]::WriteAllText((Join-Path $pkgSrc 'scripts\launcher-gui.ps1'), 'NEW_LAUNCHER_920', (New-Object Text.UTF8Encoding($false)))
            [IO.File]::WriteAllText((Join-Path $pkgSrc 'Xiaohu-Launcher.cmd'), "@echo NEW_CMD_920>`"%~dp0started.txt`"`r`n", (New-Object Text.UTF8Encoding($false)))
            [IO.File]::WriteAllText((Join-Path $pkgSrc 'victory-settings.txt'), 'SHOULD_NEVER_OVERWRITE_USER_SETTINGS', (New-Object Text.UTF8Encoding($false)))
            $manLines = New-Object System.Collections.Generic.List[string]
            $manLines.Add('# Xiaohu v9.2.0 (09 Dec 2026)')
            foreach ($relF in @('VERSION', 'Xiaohu-Launcher.cmd', 'scripts\launcher-gui.ps1', 'target\release\victory.exe', 'victory-settings.txt')) {
                $fh = (Get-FileHash -LiteralPath (Join-Path $pkgSrc $relF) -Algorithm SHA256).Hash
                $manLines.Add("$fh  $relF")
            }
            $manFile = Join-Path $pkgSrc 'RELEASE\MANIFEST.txt'
            [IO.File]::WriteAllText($manFile, (($manLines -join "`n") + "`n"), (New-Object Text.UTF8Encoding($false)))
            Copy-Item -LiteralPath "$goodKey.pub" -Destination (Join-Path $pkgSrc 'RELEASE\release-key.pub') -Force
            & $runKg "-Y sign -f `"$goodKey`" -n file `"$manFile`""

            $goodZip = Join-Path $updRoot 'Xiaohu-Victory-Nvidia-v9.2.0.zip'
            try { Add-Type -AssemblyName System.IO.Compression.FileSystem -ErrorAction SilentlyContinue } catch { }
            [System.IO.Compression.ZipFile]::CreateFromDirectory((Join-Path $updRoot 'pkg'), $goodZip)
            & $runKg "-Y sign -f `"$goodKey`" -n file `"$goodZip`""

            # Create tampered zip + wrong-key sig for signature-failure refusal tests.
            $tamperedZip = Join-Path $updRoot 'tampered.zip'
            $zBytes = [IO.File]::ReadAllBytes($goodZip)
            $zBytes[$zBytes.Length - 1] = ($zBytes[$zBytes.Length - 1] -bxor 0xFF)
            [IO.File]::WriteAllBytes($tamperedZip, $zBytes)
            $wrongSigZip = Join-Path $updRoot 'wrongsig.zip'
            Copy-Item -LiteralPath $goodZip -Destination $wrongSigZip -Force
            & $runKg "-Y sign -f `"$badKey`" -n file `"$wrongSigZip`""

            $updInfoBase = @{
                HasAssets     = $true
                RemoteVersion = '9.2.0'
                ZipName       = 'Xiaohu-Victory-Nvidia-v9.2.0.zip'
                ZipUrl        = 'https://example.invalid/good.zip'
                ZipSize       = (Get-Item -LiteralPath $goodZip).Length
                SigName       = 'Xiaohu-Victory-Nvidia-v9.2.0.zip.sig'
                SigUrl        = 'https://example.invalid/good.zip.sig'
            }

            # Case A: Refuse when game is running.
            $resRunning = Invoke-PrepareAndApplyUpdate -InstallDir $instDir -UpdateInfo $updInfoBase -GameRunning $true -KeygenPath $kgPath -NoRestart
            & $check ((-not $resRunning.Ok) -and $resRunning.Refused -and $resRunning.Error -like '*game is running*') 'updater refuses to run while the game is running'

            # Case B: Refuse tampered zip (Ed25519 signature fails).
            $dlTampered = {
                param($url, $out, $headers, $onProg)
                if ($url -like '*.sig') { Copy-Item -LiteralPath "$goodZip.sig" -Destination $out -Force }
                else { Copy-Item -LiteralPath $tamperedZip -Destination $out -Force }
                return @{ Ok = $true; Bytes = (Get-Item -LiteralPath $out).Length; Offline = $false; Error = '' }
            }
            $resTamper = Invoke-PrepareAndApplyUpdate -InstallDir $instDir -UpdateInfo $updInfoBase -KeygenPath $kgPath -HttpDownload $dlTampered -NoRestart
            $exeStillOld1 = ([IO.File]::ReadAllText((Join-Path $instDir 'target\release\victory.exe')) -ceq 'OLD_EXE_BYTES')
            & $check ((-not $resTamper.Ok) -and $resTamper.Refused -and $resTamper.Stage -eq 'verify-zip' -and $exeStillOld1) 'signature failure refuses tampered release zip and leaves install untouched'

            # Case C: Refuse zip signed by wrong Ed25519 key.
            $dlWrongKey = {
                param($url, $out, $headers, $onProg)
                if ($url -like '*.sig') { Copy-Item -LiteralPath "$wrongSigZip.sig" -Destination $out -Force }
                else { Copy-Item -LiteralPath $wrongSigZip -Destination $out -Force }
                return @{ Ok = $true; Bytes = (Get-Item -LiteralPath $out).Length; Offline = $false; Error = '' }
            }
            $resWrong = Invoke-PrepareAndApplyUpdate -InstallDir $instDir -UpdateInfo $updInfoBase -KeygenPath $kgPath -HttpDownload $dlWrongKey -NoRestart
            $exeStillOld2 = ([IO.File]::ReadAllText((Join-Path $instDir 'target\release\victory.exe')) -ceq 'OLD_EXE_BYTES')
            & $check ((-not $resWrong.Ok) -and $resWrong.Refused -and $resWrong.Stage -eq 'verify-zip' -and $exeStillOld2) 'signature failure refuses release signed by an unknown key'

            # Case D: Valid signed zip applies program files in place, preserves all user data & non-manifest files, and stages deferred launcher swap helper.
            $dlGood = {
                param($url, $out, $headers, $onProg)
                if ($url -like '*.sig') { Copy-Item -LiteralPath "$goodZip.sig" -Destination $out -Force }
                else { Copy-Item -LiteralPath $goodZip -Destination $out -Force }
                if ($null -ne $onProg) { & $onProg 100 100 }
                return @{ Ok = $true; Bytes = (Get-Item -LiteralPath $out).Length; Offline = $false; Error = '' }
            }
            $resGood = Invoke-PrepareAndApplyUpdate -InstallDir $instDir -UpdateInfo $updInfoBase -KeygenPath $kgPath -HttpDownload $dlGood -NoRestart
            $exeUpdated = ([IO.File]::ReadAllText((Join-Path $instDir 'target\release\victory.exe')) -ceq 'NEW_EXE_920')
            $allKept = $true
            foreach ($kf in $keepFixtures.Keys) {
                $fp = Join-Path $instDir $kf
                if (-not (Test-Path -LiteralPath $fp -PathType Leaf) -or ([IO.File]::ReadAllText($fp) -cne $keepFixtures[$kf])) {
                    $allKept = $false
                }
            }
            $launcherStillDeferred = ([IO.File]::ReadAllText((Join-Path $instDir 'scripts\launcher-gui.ps1')) -ceq 'OLD_LAUNCHER') -and ($resGood.Plan.Deferred -contains 'scripts\launcher-gui.ps1') -and ($resGood.Plan.Deferred -contains 'Xiaohu-Launcher.cmd')
            try { $resGood.Lock.Dispose() } catch { }
            $helperExists = $resGood.HelperCmd -and (Test-Path -LiteralPath $resGood.HelperCmd -PathType Leaf)
            $helperText = if ($helperExists) { [IO.File]::ReadAllText($resGood.HelperCmd) } else { '' }
            $stageSameDrive = [IO.Path]::GetPathRoot($resGood.StagingDir) -ieq [IO.Path]::GetPathRoot($instDir)
            & $check ($resGood.Ok -and $exeUpdated -and $allKept -and $launcherStillDeferred -and $helperExists -and $stageSameDrive -and ($helperText -like '*scripts\launcher-gui.ps1*') -and ($resGood.Plan.SkippedProtected -contains 'victory-settings.txt') -and (Test-UpdateUnfinished $instDir)) 'verified signed update replaces program files in place, keeps all user data + non-manifest files, stages on install drive, and writes deferred swap .cmd'

            # Case E: the whole way, helper and restart too, in folders as players name them.
            $newInstall = {
                param([string]$Dir)
                foreach ($d in 'target\release', 'target\shader-replace', 'scripts', 'RELEASE') { [void][IO.Directory]::CreateDirectory((Join-Path $Dir $d)) }
                Copy-Item -LiteralPath "$goodKey.pub" -Destination (Join-Path $Dir 'RELEASE\release-key.pub') -Force
                foreach ($f in @{ 'VERSION' = '9.1.7'; 'target\release\victory.exe' = 'OLD_EXE_BYTES'; 'scripts\launcher-gui.ps1' = 'OLD_LAUNCHER'; 'Xiaohu-Launcher.cmd' = 'OLD_CMD'; 'target\shader-replace\gone.dxil' = 'OLD_SHADER'; 'target\shader-replace\mine.dxil' = 'MY_SHADER' }.GetEnumerator()) {
                    [IO.File]::WriteAllText((Join-Path $Dir $f.Key), $f.Value)
                }
                $gone = (Get-FileHash -LiteralPath (Join-Path $Dir 'target\shader-replace\gone.dxil') -Algorithm SHA256).Hash
                [IO.File]::WriteAllText((Join-Path $Dir 'RELEASE\MANIFEST.txt'), "# old`n$gone  target\shader-replace\gone.dxil`n$gone  target\shader-replace\mine.dxil`n")
            }
            $readIn = { param([string]$Dir, [string]$Rel) try { [IO.File]::ReadAllText((Join-Path $Dir $Rel)).Trim() } catch { '' } }
            $oddNames = @('Xiaohu (1)', '[Repack] x', "it's here", 'Mods & Co', '100% game', 'Games!', 'a^b', ('Jos' + [char]0xe9), ([string][char]0x6e38 + [char]0x620f), ([string][char]0x0418 + [char]0x0433))
            foreach ($odd in $oddNames) {
                $dir = Join-Path $updRoot $odd
                & $newInstall $dir
                $res = Invoke-PrepareAndApplyUpdate -InstallDir $dir -UpdateInfo $updInfoBase -LauncherPid 2147483600 -KeygenPath $kgPath -HttpDownload $dlGood
                $shown = $odd -replace '[^\x20-\x7e]', '?'
                if ($res.Ok) {
                    $res.Lock.Dispose()
                    $hp = Start-CmdWindow "/d /c `"`"$($res.HelperCmd)`"`"" $dir -Hidden
                    [void]$hp.WaitForExit(60000)
                }
                & $check ($res.Ok -and (& $readIn $dir 'VERSION') -eq '9.2.0' -and (& $readIn $dir 'scripts\launcher-gui.ps1') -ceq 'NEW_LAUNCHER_920' -and (& $readIn $dir 'target\release\victory.exe') -ceq 'NEW_EXE_920' -and
                    (& $readIn $dir 'started.txt') -ceq 'NEW_CMD_920' -and -not (Test-UpdateUnfinished $dir)) "update, helper and restart work in a folder called '$shown'$(if (-not $res.Ok) { ": $($res.Error)" })"
                if ($odd -eq $oddNames[0]) {
                    & $check ((& $readIn $dir 'target\shader-replace\gone.dxil') -eq '' -and (& $readIn $dir 'target\shader-replace\mine.dxil') -ceq 'MY_SHADER') 'a replacement shader the new release dropped is taken away, a changed one stays'
                    Remove-StaleUpdateStaging $dir
                    & $check (-not (Test-Path -LiteralPath (Join-Path $dir '.xiaohu-update'))) 'the next start clears the finished update away'
                }
            }

            # Case F: a rightly signed OLD release under a new number is refused.
            $dir = Join-Path $updRoot 'replay'
            & $newInstall $dir
            $replay = $updInfoBase.Clone(); $replay.RemoteVersion = '9.9.0'
            $res = Invoke-PrepareAndApplyUpdate -InstallDir $dir -UpdateInfo $replay -KeygenPath $kgPath -HttpDownload $dlGood -NoRestart
            & $check ((-not $res.Ok) -and $res.Refused -and $res.Stage -eq 'verify-version' -and (& $readIn $dir 'target\release\victory.exe') -ceq 'OLD_EXE_BYTES') 'a signed package with another version inside than the one offered is refused'

            # Case G: one file in use: nothing is changed at all. A file that cannot be placed later: everything comes back.
            $dir = Join-Path $updRoot 'inuse'
            & $newInstall $dir
            $hold = [IO.File]::Open((Join-Path $dir 'target\release\victory.exe'), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
            try { $res = Invoke-PrepareAndApplyUpdate -InstallDir $dir -UpdateInfo $updInfoBase -KeygenPath $kgPath -HttpDownload $dlGood -NoRestart } finally { $hold.Dispose() }
            & $check ((-not $res.Ok) -and $res.Error -like 'Nothing was changed*' -and (& $readIn $dir 'target\shader-replace\gone.dxil') -ceq 'OLD_SHADER' -and -not (Test-UpdateUnfinished $dir)) 'an update with a file in use changes nothing and says so'
            $srcDir = Join-Path $dir 'src'
            [void][IO.Directory]::CreateDirectory($srcDir)
            foreach ($n in 'a', 'b') { [IO.File]::WriteAllText((Join-Path $dir $n), "OLD_$n") }
            foreach ($n in 'a', 'new') { [IO.File]::WriteAllText((Join-Path $srcDir $n), "NEW_$n") }
            $res = Install-UpdateFiles -InstallDir $dir -ExtractedRoot $srcDir -RelPaths @('a', 'new', 'b') -UndoDir (Join-Path $dir 'undo')
            & $check ((-not $res.Ok) -and (& $readIn $dir 'a') -ceq 'OLD_a' -and (& $readIn $dir 'b') -ceq 'OLD_b' -and -not [IO.File]::Exists((Join-Path $dir 'new'))) 'an update that fails half way puts the old files back'

            # Case H: a second launcher window neither updates nor clears the files of the first.
            $dir = Join-Path $updRoot 'twice'
            & $newInstall $dir
            $held = Open-UpdateLock $dir
            try {
                [void][IO.Directory]::CreateDirectory((Join-Path $dir '.xiaohu-update\s-first'))
                $res = Invoke-PrepareAndApplyUpdate -InstallDir $dir -UpdateInfo $updInfoBase -KeygenPath $kgPath -HttpDownload $dlGood -NoRestart
                Remove-StaleUpdateStaging $dir
                & $check ((-not $res.Ok) -and $res.Error -like 'Another launcher*' -and (Test-Path -LiteralPath (Join-Path $dir '.xiaohu-update\s-first'))) 'a second launcher window leaves a running update alone'
            } finally { $held.Dispose() }

            # Case J: broken off after the files were placed, and in the middle of the helper: the next start puts the
            # old version back whole. A second window leaves an update alone that waits for its helper.
            foreach ($part in 'before the helper', 'in the helper', 'in the way back') {
                $dir = Join-Path $updRoot "broken $part"
                & $newInstall $dir
                $res = Invoke-PrepareAndApplyUpdate -InstallDir $dir -UpdateInfo $updInfoBase -KeygenPath $kgPath -HttpDownload $dlGood -NoRestart
                $placed = $res.Ok -and (& $readIn $dir 'target\release\victory.exe') -ceq 'NEW_EXE_920'
                $res.Lock.Dispose()
                if ($part -eq 'before the helper') {
                    Remove-StaleUpdateStaging $dir
                    & $check ($placed -and (& $readIn $dir 'target\release\victory.exe') -ceq 'NEW_EXE_920' -and (Test-Path -LiteralPath $res.HelperCmd)) 'a second launcher window leaves an update alone that waits for its helper'
                }
                if ($part -eq 'in the helper') { Copy-Item -LiteralPath (Join-Path $res.ExtractedRoot 'scripts\launcher-gui.ps1') -Destination (Join-Path $dir 'scripts\launcher-gui.ps1') -Force }
                if ($part -eq 'in the way back') { Move-Item -LiteralPath (Join-Path $res.StagingDir 'u\target\release\victory.exe') -Destination (Join-Path $dir 'target\release\victory.exe') -Force }
                Remove-StaleUpdateStaging $dir -Now
                & $check ($placed -and (& $readIn $dir 'VERSION') -eq '9.1.7' -and (& $readIn $dir 'target\release\victory.exe') -ceq 'OLD_EXE_BYTES' -and (& $readIn $dir 'scripts\launcher-gui.ps1') -ceq 'OLD_LAUNCHER' -and
                    (& $readIn $dir 'target\shader-replace\gone.dxil') -ceq 'OLD_SHADER' -and (Test-UpdateUnfinished $dir) -and @([IO.Directory]::GetDirectories((Join-Path $dir '.xiaohu-update'))).Count -eq 0) "an update broken off $part goes back to the whole old version and is offered again"
            }
            $res = Invoke-PrepareAndApplyUpdate -InstallDir $dir -UpdateInfo $updInfoBase -KeygenPath $kgPath -HttpDownload $dlGood -NoRestart
            $res.Lock.Dispose()
            [IO.File]::WriteAllText((Join-Path $dir 'VERSION'), "9.3.0`n")
            Remove-StaleUpdateStaging $dir -Now
            & $check ($res.Ok -and (& $readIn $dir 'target\release\victory.exe') -ceq 'NEW_EXE_920') 'a release unpacked by hand over a broken-off update stays'

            # Case K: a signature check without an end stops, is not called a tampered file, and lets go of the zip.
            $slowKg = Join-Path $updRoot 'ssh-keygen-slow.cmd'
            [IO.File]::WriteAllText($slowKg, "@ping -n 6 127.0.0.1 >nul`r`n")
            $slow = Test-Ed25519FileSignature -FilePath $goodZip -SigPath "$goodZip.sig" -PubKeyPath "$goodKey.pub" -TempDir $updRoot -KeygenPath $slowKg -TimeoutMs 700
            & $check ((-not $slow.Ok) -and $slow.Slow -and $slow.Error -like '*too long*') 'a signature check that takes too long is refused and named as that'

            # Case I: an OpenSSH too old to check signatures is not called a tampered file, and still refuses.
            $dir = Join-Path $updRoot 'twice'
            $oldKg = Join-Path $updRoot 'old-keygen.cmd'
            [IO.File]::WriteAllText($oldKg, "@echo unknown option -- Y 1>&2`r`n@exit /b 1`r`n")
            $res = Invoke-PrepareAndApplyUpdate -InstallDir $dir -UpdateInfo $updInfoBase -KeygenPath $oldKg -HttpDownload $dlGood -NoRestart
            & $check ((-not $res.Ok) -and $res.NoTool -and $res.Error -like '*too old*' -and (& $readIn $dir 'target\release\victory.exe') -ceq 'OLD_EXE_BYTES') 'an old OpenSSH client is named as the reason and nothing is installed'
            & $check ((Get-UpdateDiskErrorText (New-Object IO.IOException('x', -2147024784))) -like 'The drive is full*' -and (Get-UpdateDiskErrorText (New-Object IO.IOException('x'))) -eq '') 'a full drive is named as the reason, not the internet'
        }

        # A settings file a scanner holds for a moment is read; one held for good still throws.
        $hfPath = Join-Path $tmp 'held-settings.txt'
        [IO.File]::WriteAllText($hfPath, "VICTORY_HW_RT=1`n")
        $hfHeld = [IO.File]::Open($hfPath, 'Open', 'Read', 'None')
        $hfShell = [PowerShell]::Create().AddScript({ param($held) Start-Sleep -Milliseconds 100; $held.Dispose() }).AddArgument($hfHeld)
        try {
            $hfRun = $hfShell.BeginInvoke()
            $hfText = try { Read-VictorySettingsText $hfPath } catch { "not read: $_" }
            $null = $hfShell.EndInvoke($hfRun)
        } finally { $hfHeld.Dispose(); $hfShell.Dispose() }
        $hfHeld = [IO.File]::Open($hfPath, 'Open', 'Read', 'None')
        try { $hfGood = try { Read-VictorySettingsText $hfPath } catch { 'threw' } } finally { $hfHeld.Dispose() }
        & $check ($hfText -ceq "VICTORY_HW_RT=1`n" -and $hfGood -ceq 'threw') "a settings file held for a moment is waited for (got '$hfText', '$hfGood')"

        # The backup before a start: from the folder the game saves to, without the game's own older copies, and
        # nothing a player has is ever deleted.
        $bkRoot = Join-Path $tmp 'save-backup'
        $bkEnvNames = 'XIAOHU_DATA_DIR', 'VICTORY_DATA_DIR', 'XIAOHU_HOME', 'VICTORY_HOME', 'XIAOHU_CACHE_DIR', 'VICTORY_CONFIG', 'LOCALAPPDATA'
        $bkEnv = @{}
        foreach ($n in $bkEnvNames) { $bkEnv[$n] = [Environment]::GetEnvironmentVariable($n) }
        try {
            foreach ($n in $bkEnvNames) { [Environment]::SetEnvironmentVariable($n, $null) }
            $env:LOCALAPPDATA = Join-Path $bkRoot 'local'
            $bkFixed = Get-GameDataDir @{} $bkRoot
            # XIAOHU_HOME: taken on a PC without saves, passed over (and said) while the saves are in the old folder,
            # also when an import lies in the new one, and taken again once the game was started there.
            $xhHome = Join-Path $bkRoot 'portable'
            $xhAt = { "$(Get-GameDataDir $null $bkRoot)|$(Get-CacheDir '' $bkRoot)|$((Resolve-AppHome $null $bkRoot).Note -ne '')" }
            $xhNew = "$xhHome\data|$xhHome\cache|False"
            $xhOld = "$bkRoot\local\victory\data|$bkRoot\local\victory\cache|True"
            $env:XIAOHU_HOME = $xhHome
            $xhGot = @(& $xhAt)
            foreach ($d in "$bkRoot\local\victory", $xhHome) {
                $null = New-Item -ItemType Directory -Force -Path "$d\data\7952987A\saves\1"
                [IO.File]::WriteAllText("$d\data\7952987A\saves\1\slot.bin", 'mine')
                $xhGot += & $xhAt
            }
            [IO.File]::WriteAllText("$xhHome\data\.game-7952987A-in-use", '1')
            $xhGot += & $xhAt
            Remove-Item -LiteralPath "$xhHome\data\.game-7952987A-in-use"
            $null = New-Item -ItemType Directory -Force -Path "$xhHome\data\7952987A\save-backups\saves-20261224-101010"
            $xhGot += & $xhAt
            # The root of a drive is a folder too, not where Windows happens to be on that drive.
            $drive = [IO.Path]::GetPathRoot($bkRoot)
            $rootGot = @(foreach ($k in 'XIAOHU_HOME', 'VICTORY_HOME') {
                    foreach ($v in $drive, $drive.TrimEnd('\')) {
                        $env:XIAOHU_HOME = $null; $env:VICTORY_HOME = $null
                        Remove-Item -LiteralPath "$bkRoot\local" -Recurse -Force -ErrorAction SilentlyContinue
                        [Environment]::SetEnvironmentVariable($k, $v)
                        "$(Get-GameDataDir $null $bkRoot)|$(Get-CacheDir '' $bkRoot)|$(Get-FolderTrouble $null $bkRoot)"
                    }
                }) | Select-Object -Unique
            $env:VICTORY_HOME = $null
            # A folder that cannot be used is said, and no other takes its place.
            $free = 'ZYXWVUTSRQPONMLKJIHG'.ToCharArray() | Where-Object { -not [IO.Directory]::Exists("${_}:\") } | Select-Object -First 1
            $badGot = @(foreach ($k in 'XIAOHU_HOME', 'VICTORY_HOME', 'XIAOHU_DATA_DIR', 'VICTORY_DATA_DIR') {
                    foreach ($v in 'C:\so|not', $(if ($free) { "${free}:\portable" })) {
                        if (-not $v) { continue }
                        [Environment]::SetEnvironmentVariable($k, $v)
                        $why = Get-FolderTrouble $null $bkRoot
                        $dir = Get-GameDataDir $null $bkRoot
                        if (-not $why.StartsWith("$k names $v, which cannot be used: ")) { "$k=$v was not said ($why)" }
                        if ($dir -and -not $dir.StartsWith($v)) { "$k=$v became $dir" }
                        [Environment]::SetEnvironmentVariable($k, $null)
                    }
                })
            # A folder of 300 characters, played from, beside saves in the old one.
            $deepHome = "$bkRoot\deep"
            while ($deepHome.Length -lt 300) { $deepHome += '\' + ('d' * 30) }
            $null = [IO.Directory]::CreateDirectory("\\?\$deepHome\data")
            [IO.File]::WriteAllText("\\?\$deepHome\data\.game-7952987A-in-use", '1')
            $null = New-Item -ItemType Directory -Force -Path "$bkRoot\local\victory\data\7952987A\saves"
            [IO.File]::WriteAllText("$bkRoot\local\victory\data\7952987A\saves\slot.bin", 'old')
            $env:XIAOHU_HOME = $deepHome
            $deepGot = Get-GameDataDir $null $bkRoot
            [IO.Directory]::Delete("\\?\$bkRoot\deep", $true)
            $env:XIAOHU_HOME = $null
            $xhGot += "$(Get-GameDataDir @{ XIAOHU_HOME = '"portable"'; VICTORY_HOME = 'other' } $bkRoot)|$(Get-CacheDir '' $bkRoot @{ XIAOHU_HOME = 'portable' })|False"
            Remove-Item -LiteralPath "$bkRoot\local", $xhHome -Recurse -Force
            $env:VICTORY_HOME = Join-Path $bkRoot 'home'
            $bkHome = Get-GameDataDir @{} $bkRoot
            $env:VICTORY_DATA_DIR = '"' + (Join-Path $bkRoot 'old-name') + '"'
            $bkOld = Get-GameDataDir @{} $bkRoot
            $env:XIAOHU_DATA_DIR = Join-Path $bkRoot 'new-name'
            $bkNew = Get-GameDataDir @{ VICTORY_DATA_DIR = 'from-the-file' } $bkRoot
            $bkFile = Get-GameDataDir @{ XIAOHU_DATA_DIR = 'from-the-file' } $bkRoot
        } finally {
            foreach ($n in $bkEnvNames) { [Environment]::SetEnvironmentVariable($n, $bkEnv[$n]) }
        }
        & $check ((@($rootGot) -join ';') -eq "${drive}data|${drive}cache|") "the root of a drive can be the program's folder (got $(@($rootGot) -join ';'))"
        & $check ($badGot.Count -eq 0) "a folder named for the saves that cannot be used is said, and no other takes its place$(if ($badGot.Count) { ": $($badGot -join '; ')" })"
        & $check ($deepGot -eq "$deepHome\data") "a folder of $($deepHome.Length) characters is found again"
        $lpShort = 'C:\' + ('a' * 96); $lpDrive = 'C:\' + ('a' * 97); $lpShare = '\\pc\share\' + ('a' * 90)
        $lpText = foreach ($f in 'launch-checks.ps1', 'play-gta6-framegen.ps1') { [regex]::Match([IO.File]::ReadAllText((Join-Path $scripts $f)), '(?s)function ConvertTo-LongPath.*?\n\}').Value }
        & $check ((ConvertTo-LongPath $lpShort) -ceq $lpShort -and (ConvertTo-LongPath $lpDrive) -ceq "\\?\$lpDrive" -and (ConvertTo-LongPath $lpShare) -ceq ('\\?\UNC\' + $lpShare.Substring(2)) -and (ConvertTo-LongPath "\\?\$lpDrive") -ceq "\\?\$lpDrive" -and $lpText[0] -and $lpText[0] -ceq $lpText[1]) 'long paths of drives and network folders get the form Windows takes, the same in both scripts'
        $xhWant = @($xhNew, $xhOld, $xhOld, $xhNew, $xhNew, $xhNew)
        & $check (($xhGot -join "`n") -eq ($xhWant -join "`n")) "XIAOHU_HOME counts for saves and shaders, and never takes the saves out of sight$(if (($xhGot -join "`n") -ne ($xhWant -join "`n")) { ": $($xhGot -join '; ')" })"
        & $check ($bkFixed -eq (Join-Path $bkRoot 'local\victory\data') -and $bkHome -eq (Join-Path $bkRoot 'home\data') -and $bkOld -eq (Join-Path $bkRoot 'old-name') -and $bkNew -eq (Join-Path $bkRoot 'new-name') -and $bkFile -eq (Join-Path $bkRoot 'from-the-file')) 'the backup looks for the saves where the start sends the game: settings file, window, old name, home, default'

        $bkPut = {
            param($rel, $text)
            $p = Join-Path $bkRoot $rel
            $null = New-Item -ItemType Directory -Force -Path (Split-Path -Parent $p)
            [IO.File]::WriteAllText($p, $text)
        }
        & $bkPut 'data\7952987A\saves\1\slot.bin' 'live'
        & $bkPut 'data\7952987A\storage\a.bin' 'store'
        & $bkPut 'data\7952987A\settings.ini' 'x=1'
        & $bkPut 'data\7952987A\temp\crash.dmp' 'dump'
        foreach ($i in 1..5) { & $bkPut "data\7952987A\save-backups\saves-2026122$i-101010\1\slot.bin" "old $i" }
        & $bkPut 'data\7952987A\save-backups\saves-backup-20261220-101010.zip' 'zip'
        & $bkPut 'data\00000000\saves\1\slot.bin' 'zero'
        & $bkPut 'data\00000000\save-backups\saves-20261201-101010\1\slot.bin' 'zero old'
        & $bkPut 'out\7952987A-20261201-101010-before-nvidia\saves\1\slot.bin' 'a backup of before'
        # In a scope of its own: that script's parameters have the names of variables here.
        $bk = & {
            param($script, $root)
            . $script
            $r = @{}
            foreach ($n in 1..2) { $r["run$n"] = Backup-GameSaves -DataDir (Join-Path $root 'data') -Destination (Join-Path $root "out\b$n") -KeptRoot (Join-Path $root 'out') }
            # The saves of 00000000 were brought over: it is an old copy from then on.
            $null = New-Item -ItemType Directory -Force -Path (Join-Path $root 'data\7952987A\save-backups\zero-id-recovery-20261224-101010')
            [IO.File]::WriteAllText((Join-Path $root 'data\7952987A\save-backups\zero-id-recovery-20261224-101010\z.bin'), 'z')
            $r.run3 = Backup-GameSaves -DataDir (Join-Path $root 'data') -Destination (Join-Path $root 'out\b3') -KeptRoot (Join-Path $root 'out')
            $r.none = Test-ZeroIdSaves (Join-Path $root 'nowhere')
            # A log another program holds open is no reason to stop the start; a save is.
            $log = [IO.File]::Open((Join-Path $root 'data\7952987A\settings.ini'), 'Open', 'ReadWrite', 'None')
            try { $r.log = Backup-GameSaves -DataDir (Join-Path $root 'data') -Destination (Join-Path $root 'out\b4') -KeptRoot '' } finally { $log.Dispose() }
            $save = [IO.File]::Open((Join-Path $root 'data\7952987A\saves\1\slot.bin'), 'Open', 'ReadWrite', 'None')
            try { $null = Backup-GameSaves -DataDir (Join-Path $root 'data') -Destination (Join-Path $root 'out\b5') -KeptRoot ''; $r.save = 'went on' } catch { $r.save = 'stopped' } finally { $save.Dispose() }
            # A full drive: not begun, or taken away again. Another error leaves what was copied, under a name that says so.
            $data = Join-Path $root 'data'
            $r.bytes = Get-SaveBackupBytes $data
            $broken = { param($error1) { param($From, $To) [IO.File]::WriteAllText("$To\half.bin", 'half'); throw $error1 }.GetNewClosure() }
            $tries = @{
                low     = @{ FreeBytes = 2 * $r.bytes + 256MB - 1 }
                full    = @{ Copy = (& $broken (New-Object IO.IOException('full', -2147024784))) }
                other   = @{ Copy = (& $broken (New-Object IO.IOException('held', -2147024864))) }
                enough  = @{ FreeBytes = 2 * $r.bytes + 256MB }
                unknown = @{ FreeBytes = -1 }
            }
            foreach ($t in $tries.Keys) {
                $to = Join-Path $root "starts-$t"
                $null = New-Item -ItemType Directory -Force -Path $to
                $with = $tries[$t]
                $got = New-StartBackup -DataDir $data -Root $to @with
                $r[$t] = "$([bool]$got.Skipped)|$($got.Files)|$(@(Get-ChildItem -LiteralPath $to -Directory | Where-Object { $_.Name -like '7952987A-2*' } | ForEach-Object { $_.Name -replace '^7952987A-\d{8}-\d{6}-', '' }) -join ',')"
            }
            # A backup folder the player named that cannot be used is said; the next one takes the backup.
            $file = Join-Path $root 'a-file'
            [IO.File]::WriteAllText($file, 'x')
            $r.root = @(Find-BackupRoot @($file, '') @((Join-Path $root 'second')) 6>&1 | ForEach-Object { "$_" })
            $r.rootNamed = @(Find-BackupRoot @((Join-Path $root 'first')) @((Join-Path $root 'second')) 6>&1 | ForEach-Object { "$_" })
            # Saves under a path of more than 260 characters.
            $deep = $root
            while ($deep.Length -lt 200) { $deep += '\' + ('d' * 30) }
            $slot = "\\?\$deep\7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SARC0015-f3ad35e1a05a7da0\v1"
            $null = [IO.Directory]::CreateDirectory($slot)
            [IO.File]::WriteAllText("$slot\0", 'deep')
            $r.deep = Backup-GameSaves -DataDir $deep -Destination (Join-Path $root 'out\b6') -KeptRoot (Join-Path $root 'out')
            [IO.Directory]::Delete("\\?\$root\$($deep.Substring($root.Length + 1).Split('\')[0])", $true)
            $r
        } (Join-Path $scripts 'play-gta6-framegen.ps1') $bkRoot
        $bkRead = { param($rel) $p = Join-Path $bkRoot $rel; if (Test-Path -LiteralPath $p -PathType Leaf) { [IO.File]::ReadAllText($p) } else { '' } }
        & $check ($bk.run1.Files -eq 4 -and $bk.run1.Bad -eq 0 -and $bk.run1.Other -eq 0 -and (& $bkRead 'out\b1\saves\1\slot.bin') -eq 'live' -and (& $bkRead 'out\b1\storage\a.bin') -eq 'store' -and (& $bkRead 'out\b1\00000000\saves\1\slot.bin') -eq 'zero') "a backup holds the saves of the title and of 00000000 ($($bk.run1.Files) files)"
        & $check (-not (Test-Path -LiteralPath (Join-Path $bkRoot 'out\b1\save-backups')) -and -not (Test-Path -LiteralPath (Join-Path $bkRoot 'out\b1\temp')) -and -not (Test-Path -LiteralPath (Join-Path $bkRoot 'out\b1\00000000\save-backups'))) 'older backups and crash dumps are not copied again'
        & $check ($bk.run1.Kept -eq 1 -and $bk.run2.Kept -eq 0 -and $bk.run3.Kept -eq 1 -and (& $bkRead 'out\7952987A-imports\saves-backup-20261220-101010.zip') -eq 'zip' -and (& $bkRead 'out\7952987A-imports\zero-id-recovery-20261224-101010\z.bin') -eq 'z' -and @(Get-ChildItem -LiteralPath (Join-Path $bkRoot 'out\7952987A-imports')).Count -eq 2) 'import zips and recovered saves are kept once, not at every start'
        & $check ($bk.run3.Files -eq 3 -and -not $bk.none) '00000000 is left out once its saves were brought over, and where there is none'
        & $check ($bk.low -eq 'True||' -and $bk.full -eq 'True||' -and $bk.other -eq 'True||before-nvidia-incomplete' -and $bk.enough -like 'False|*|before-nvidia' -and $bk.unknown -eq $bk.enough) "a backup needs room, and leaves nothing behind on a full drive ($($bk.low); $($bk.full); $($bk.other); $($bk.enough); $($bk.unknown))"
        & $check ($bk.root.Count -eq 2 -and $bk.root[0].Contains("$bkRoot\a-file (") -and $bk.root[0].Contains("$bkRoot\second") -and $bk.root[1] -eq "$bkRoot\second" -and ($bk.rootNamed -join '|') -eq "$bkRoot\first") "a backup folder that cannot be used is named to the player ($($bk.root -join '; '))"
        & $check ($bk.deep.Files -eq 1 -and $bk.deep.Bad -eq 0) 'saves under a path of more than 260 characters are backed up'
        & $check ($bk.log.Bad -eq 0 -and $bk.log.Other -eq 1 -and $bk.save -eq 'stopped') 'a settings file that is held open is only named; a save that cannot be copied makes no backup'
        & $check ((& $bkRead 'out\7952987A-20261201-101010-before-nvidia\saves\1\slot.bin') -eq 'a backup of before' -and @(Get-ChildItem -LiteralPath (Join-Path $bkRoot 'data\7952987A\save-backups')).Count -eq 7) 'no backup a player has is deleted or changed'

        # What a bare Windows lacks, and the scripts every player runs from a folder with brackets in its name.
        $rtDir = Join-Path $tmp 'rt'; $rtSys = Join-Path $tmp 'rt-sys'
        [void][IO.Directory]::CreateDirectory($rtDir); [void][IO.Directory]::CreateDirectory($rtSys)
        $rtNone = Get-MissingRuntimeLine $rtDir $rtSys
        [IO.File]::WriteAllText((Join-Path $rtSys 'VCRUNTIME140.dll'), 'x'); [IO.File]::WriteAllText((Join-Path $rtDir 'MSVCP140.dll'), 'x')
        & $check ($rtNone -like '*VCRUNTIME140.dll, MSVCP140.dll*vc_redist*' -and (Get-MissingRuntimeLine $rtDir $rtSys) -eq '' -and (Get-MissingRuntimeLine $rtDir) -eq '') 'missing Visual C++ files are named with their download, and nothing is said when they are there'
        $rtOld = Get-OldRuntimeLine $rtDir $rtSys
        [IO.File]::WriteAllText((Join-Path $rtSys 'VCRUNTIME140_1.dll'), 'x')
        & $check ($rtOld -like '*VCRUNTIME140_1.dll*vc_redist*' -and (Get-OldRuntimeLine $rtDir $rtSys) -eq '' -and (Get-OldRuntimeLine $rtDir (Join-Path $tmp 'rt-none')) -eq '') 'Visual C++ files without VCRUNTIME140_1.dll are called old, which stops nothing'

        # What a start that fails says: in every language, and from this script alone where there is no language file.
        $stGone = @(foreach ($tag in $SupportedLocales) {
                $own = ([IO.File]::ReadAllText((Join-Path $repo "locales\$tag.json"), [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
                foreach ($k in $StartEnglish.Keys) { if (-not $own."launcher.start.$k" -or (Get-StartText $k @() $tag) -cne $own."launcher.start.$k") { "${tag}:$k" } }
                foreach ($k in 'game_file_bad', 'game_file_cloud', 'game_file_unreadable', 'image_blocked', 'image_held', 'image_taken') { if (-not $own."start.$k") { "${tag}:start.$k" } }
            })
        $stEn = @($locEn.Messages.Keys | Where-Object { $_ -like 'launcher.start.*' -and $locEn.Messages[$_] -cne $StartEnglish[$_.Substring(15)] })
        & $check ($StartEnglish.Count -ge 11 -and $stGone.Count -eq 0 -and $stEn.Count -eq 0 -and (Get-StartText 'exe_missing_short' @() 'xx') -ceq $StartEnglish.exe_missing_short) "a failed start is explained in $($SupportedLocales.Count) languages$(if ($stGone.Count + $stEn.Count) { ": wrong $(@($stGone) + @($stEn) -join ', ')" })"

        # Codes that say nothing by themselves, and the words the program ended with.
        $exDir = Join-Path $tmp 'ended'; $exOk = Join-Path $tmp 'ended-with-d3d12'
        [void][IO.Directory]::CreateDirectory($exDir); [void][IO.Directory]::CreateDirectory((Join-Path $exOk 'D3D12')); [IO.File]::WriteAllText((Join-Path $exOk 'D3D12\D3D12Core.dll'), 'x')
        $exTooOld = "D3D12 runtime: the Direct3D 12 of this Windows is too old for the game. It needs Microsoft's newer one: run Get-D3D12.cmd"
        $exNoCard = @('[preload] disk space on C:', "$([char]27)[31m2026-12-25T10:00:00Z ERROR xiaohu_gpu::host: host device: no usable D3D12 device (no enhanced barriers), so xiaohu stops here")
        $exChain = @('Preloading 5 pipelines', 'Error: opening the game archive', '', 'Caused by:', '    0: reading D:\game\shaders.rpf', '    1: The device is not ready. (os error 21)')
        # What a card that works writes, before anything else ends the build.
        $exWell = @('Xiaohu host device: created on default D3D12 adapter', '2026-12-25T10:00:00Z  INFO xiaohu_gpu::host: host device: D3D12 device made', '2026-12-25T10:00:00Z  INFO xiaohu_gpu::host: host device: depth bounds test supported=true',
            '2026-12-25T10:00:00Z  WARN xiaohu_gpu::host: host device: no native 16-bit shader operations')
        $exSaid = {
            param($code, $lines, $dir, $avx = $true, $last = '')
            function Test-Avx2Known { $avx }
            Get-PrepareFailureText $code $lines $last $dir
        }
        $exMissing = "$($StartEnglish.d3d12_missing.Substring(0, 30))*"; $exRefused = "$($StartEnglish.card_refused.Substring(0, 30))*"
        $exBad = @(
            @('Windows too old', (& $exSaid 78 (@($exTooOld) + $exNoCard) $exDir), "$exMissing*no enhanced barriers*"),
            @('card', (& $exSaid 78 $exNoCard $exOk), "$exRefused*no enhanced barriers*"),
            @('card, with a Windows that is new enough', (& $exSaid 78 $exNoCard $exDir), "$exRefused*no enhanced barriers*"),
            @('unsupported card, no file', (& $exSaid 78 @('host device: unsupported GPU: it does not support mesh shaders') $exDir), "$exRefused*mesh shaders*"),
            @('later', (& $exSaid 78 @('host device: the D3D12 device was made, but creating the copy fence failed') $exDir), "$exRefused*copy fence*"),
            @('78 without a word, no file', (& $exSaid 78 @() $exDir), $exMissing),
            @('78 without a word', (& $exSaid 78 @() $exOk), $exRefused),
            @('runtime', (& $exSaid -1073741515 @() $exOk), '*Visual C++*vc_redist*'),
            @('old runtime', (& $exSaid -1073741511 @() $exOk), '*Visual C++*vc_redist*'),
            @('processor', (& $exSaid -1073741795 @() $exOk $false), '*AVX2*'),
            @('a crash with AVX2', (& $exSaid -1073741795 @() $exOk $true), 'Shader build stopped with exit code -1073741795.'),
            @('a crash later on', (& $exSaid -1073741795 $exWell $exOk $false), 'Shader build stopped with exit code -1073741795.'),
            @('chain', (& $exSaid 1 $exChain $exOk), '*opening the game archive: reading D:\game\shaders.rpf: The device is not ready. (os error 21)'),
            @('own words', (& $exSaid 1 $exChain $exOk $true 'Disk too full'), '*: Disk too full'),
            @('a crash of a card that works', (& $exSaid -1073741819 $exWell $exOk), 'Shader build stopped with exit code -1073741819.')
        ) | Where-Object { $_[1] -notlike $_[2] } | ForEach-Object { "$($_[0]): $($_[1])" }
        & $check (@($exBad).Count -eq 0) "a shader preparation that ended says why and what to do$(if ($exBad) { ": $($exBad -join '; ')" })"

        # The program's words are UTF-8: the name of an NVIDIA profile in the player's own letters.
        $u8Dir = Join-Path $tmp 'utf8-exe'; [void][IO.Directory]::CreateDirectory($u8Dir)
        $u8Word = -join [char[]](0x41F, 0x443, 0x442, 0x44C, 0x20, 0x4E2D)
        [IO.File]::WriteAllText((Join-Path $u8Dir 'said.txt'), "victory.exe: profile `"$u8Word`", shader heap not set (the driver's 512 MiB)", (New-Object Text.UTF8Encoding($false)))
        [IO.File]::WriteAllText((Join-Path $u8Dir 'fake.cmd'), "@type `"%~dp0said.txt`"`r`n")
        $u8Heap = Get-NvidiaShaderHeapStatus (Join-Path $u8Dir 'fake.cmd') 'NVIDIA GeForce RTX 4070' 12288
        & $check ($u8Heap.ProfileName -ceq $u8Word) "the name of an NVIDIA profile keeps its letters (got '$($u8Heap.ProfileName)')"

        # A release without its victory.exe was not left to be built.
        $reDir = Join-Path $tmp 'release-without-exe'; [void][IO.Directory]::CreateDirectory((Join-Path $reDir 'RELEASE'))
        $reTree = Get-ShaderKey '' '' $reDir
        [IO.File]::WriteAllText((Join-Path $reDir 'RELEASE\MANIFEST.txt'), "# Xiaohu`n")
        $reGone = Get-ShaderKey '' '' $reDir
        $reWords = & { $repo = $reDir; Get-NoEngineText 'not built'; Get-NoEngineText 'not built' -Short }
        & $check ($reTree.Error -like '*not built yet*' -and $reGone.Error -ceq (Get-StartText 'exe_missing') -and $reWords[0] -ceq (Get-StartText 'exe_missing') -and $reWords[1] -ceq (Get-StartText 'exe_missing_short')) 'a release without victory.exe is told to look in the quarantine, a source tree to build'

        # The game's program by its size and marks.
        $gnShort = Get-GameFileNote $fake; $gnOk = Get-GameFileNote $ghOkDir
        [IO.File]::SetAttributes($ghCloudExe, [IO.FileAttributes]::Offline)
        $gnCloud = Get-GameFileNote $ghCloudDir
        [IO.File]::SetAttributes($ghCloudExe, [IO.FileAttributes]::Normal)
        & $check ($gnShort.Stop -and $gnShort.Text -like '*game_scarlett_master.exe*0 bytes*' -and -not $gnCloud.Stop -and $gnCloud.Text -like '*game_scarlett_master.exe*' -and -not $gnOk.Stop -and $gnOk.Text -eq '') 'a cut-off copy of the game stops the start, one in cloud storage is only named'

        # The program as a link, as made to keep one copy of the game on another drive. (Needs developer mode or an
        # administrator: left out where Windows makes none.) What it leads to counts, and one that leads nowhere is no short copy.
        $lnDirs = @{}
        foreach ($c in @('whole', $ghOkExe), @('short', (Join-Path $fake 'game_scarlett_master.exe')), @('nowhere', (Join-Path $tmp 'gone.exe'))) {
            $lnDirs[$c[0]] = Join-Path $tmp "link $($c[0])"; [void][IO.Directory]::CreateDirectory($lnDirs[$c[0]])
            & $env:ComSpec /c "mklink `"$(Join-Path $lnDirs[$c[0]] 'game_scarlett_master.exe')`" `"$($c[1])`" >nul 2>nul"
        }
        [void](New-Item -ItemType Junction -Path (Join-Path $tmp 'link folder') -Target $ghOkDir)
        $lnFolder = Get-GameExeHealth (Join-Path $tmp 'link folder')
        [IO.Directory]::Delete((Join-Path $tmp 'link folder'))
        if ((Get-Item -LiteralPath (Join-Path $lnDirs.whole 'game_scarlett_master.exe') -Force -ErrorAction SilentlyContinue).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            $lnGot = @(foreach ($n in 'whole', 'short', 'nowhere') { (Get-GameExeHealth $lnDirs[$n]).State; [string](Get-GameFileNote $lnDirs[$n]).Stop }) -join ','
            & $check ($lnGot -eq 'ok,False,incomplete,True,ok,False' -and (Get-GameExeHealth $lnDirs.whole).Bytes -eq (1MB + 64)) "the game's program as a symbolic link starts as the file it leads to (got $lnGot)"
        } else { Write-Host 'ok: (Windows makes no symbolic links for this user: that test is left out)' }
        & $check ($lnFolder.State -eq 'ok') 'a game folder that is a junction is the folder it leads to'

        # A folder nobody may write in (Program Files): refused here for this user, and given back afterwards.
        $nwDir = Join-Path $tmp 'no-writing'; $nwScripts = Join-Path $nwDir 'scripts'
        [void][IO.Directory]::CreateDirectory($nwScripts)
        foreach ($f in 'launch-checks.ps1', 'get-d3d12.ps1', 'get-amd-fsr.ps1', 'get-nvidia-sdks.ps1', 'get-intel-xess.ps1', 'get-nvidia-vfg.ps1') { Copy-Item -LiteralPath (Join-Path $scripts $f) -Destination $nwScripts }
        $nwWho = "*$([Security.Principal.WindowsIdentity]::GetCurrent().User.Value)"
        $nwBefore = Test-FolderRefused (Join-Path $nwDir 'not\made\yet')
        & "$env:SystemRoot\System32\icacls.exe" $nwDir /deny "${nwWho}:(OI)(CI)(WD,AD)" | Out-Null
        try {
            $nwAfter = Test-FolderRefused (Join-Path $nwDir 'not\made\yet')
            $nwText = Get-FolderRefusedText (Join-Path $nwDir 'not\made\yet') $nwDir
            $nwLink = Get-FolderRefusedText (Join-Path $env:LOCALAPPDATA 'victory-run\target\release\D3D12') $nwDir
            $nwSave = try { $null = Save-GameDir $nwDir $fake; 'saved' } catch { Get-SaveFailureText $_ 'raw: ' $nwDir }
            $nwLoud = @(foreach ($f in 'get-d3d12.ps1', 'get-amd-fsr.ps1', 'get-nvidia-sdks.ps1', 'get-intel-xess.ps1', 'get-nvidia-vfg.ps1') {
                    $said = try { & (Join-Path $nwScripts $f) 6>$null; 'went on' } catch { $_.Exception.Message }
                    if ("$said" -cne $StartEnglish.folder_readonly.Replace('{0}', $nwDir)) { "${f}: $said" }
                })
        } finally { & "$env:SystemRoot\System32\icacls.exe" $nwDir /remove:d $nwWho | Out-Null }
        & $check (-not $nwBefore -and $nwAfter -and $nwText -like "*$nwDir*" -and (Get-FolderRefusedText $nwDir (Join-Path $tmp 'elsewhere')) -eq '' -and $nwSave -ceq $nwText -and $nwLink -ceq $nwText) "a folder nobody may write in is named, with where to move it (got '$nwSave')"
        & $check ($nwLoud.Count -eq 0) "the download scripts say so before they fetch anything$(if ($nwLoud.Count) { ": $($nwLoud -join '; ')" })"
        $globs = @(foreach ($f in @(Get-ChildItem -LiteralPath $scripts -Filter 'get-*.ps1' -File) + @(Get-Item -LiteralPath (Join-Path $scripts 'play-foxhound.ps1'))) {
                $tk = $null; $er = $null
                $ast = [System.Management.Automation.Language.Parser]::ParseFile($f.FullName, [ref]$tk, [ref]$er)
                if ($er.Count) { "$($f.Name) does not parse" }
                foreach ($c in $ast.FindAll({ param($n) $n -is [System.Management.Automation.Language.CommandAst] }, $true)) {
                    $text = $c.Extent.Text
                    if ($c.GetCommandName() -in 'Test-Path', 'Get-FileHash', 'Move-Item', 'Copy-Item', 'Get-Item', 'Remove-Item', 'Expand-Archive', 'Push-Location', 'Resolve-Path' -and $text -notmatch '-LiteralPath|Env:' -and $text -notmatch '^Copy-Item -Destination') { "$($f.Name): $text" }
                }
            })
        & $check ($globs.Count -eq 0) "the start and download scripts take every path as it is written$(if ($globs.Count) { ": $($globs -join '; ')" })"

        # Last-run FPS extraction (host FPS and FG shown FPS).
        $fpsLinesHost = @(
            '2026-12-09T19:36:02.418320Z  INFO xiaohu_gpu::host: 30.0 fps, 33.3 ms/frame (0.2 ms preparing), 4 draws/frame'
            '2026-12-09T19:36:07.518186Z  INFO xiaohu_gpu::host: 42.4 fps, 23.5 ms/frame (0.2 ms preparing), 1200 draws/frame'
            '2026-12-09T19:36:12.641687Z  INFO xiaohu_gpu::host: 45.0 fps, 22.2 ms/frame (0.2 ms preparing), 1300 draws/frame'
        )
        $fpsHost = Read-LastRunFpsFromLines $fpsLinesHost
        $fpsLinesFg = $fpsLinesHost + @(
            "2026-12-09T19:36:12.307398Z  INFO xiaohu_gpu::dlssfg: frame generation DLSS 2x: per second 41.0 frames generated by DLSS and 0.0 by FSR, 41.0 presented by it, 42.0 of the title's frames"
        )
        $fpsFg = Read-LastRunFpsFromLines $fpsLinesFg
        & $check ($fpsHost.Text -eq '42.4 fps' -and $fpsFg.Text -eq '83.0 fps (FG)') "Read-LastRunFpsFromLines extracts host ($($fpsHost.Text)) and FG shown ($($fpsFg.Text)) FPS"
    } finally {
        try { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue } catch { }
    }

    $realStampsAfter = Get-RealSettingsWatchStamps $repo
    $stampDiffs = Compare-RealSettingsWatchStamps $realStampsBefore $realStampsAfter
    & $check ($stampDiffs.Count -eq 0) ("real profile and repo settings files untouched during headless self-test" + $(if ($stampDiffs.Count) { ": $($stampDiffs -join '; ')" } else { '' }))

    Test-PadParts $check

    if ($fails.Count) {
        Write-Host "headless self-test: $($fails.Count) FAILED"
        exit 1
    }
    Write-Host 'headless self-test: ok'
    exit 0
}

if ($SelfTest -and -not $Preview -and -not $Snapshot) {
    Invoke-SelfTestHeadless
}

# WPF needs a single-threaded apartment (Xiaohu-Launcher.cmd passes -STA; started otherwise, start again with it).
if ([Threading.Thread]::CurrentThread.GetApartmentState() -ne [Threading.ApartmentState]::STA) {
    $self = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
    $again = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-STA', '-File', $PSCommandPath)
    if ($SelfTest) { $again += '-SelfTest' }
    if ($SchemaFixture) { $again += @('-SchemaFixture', $SchemaFixture) }
    if ($Preview) {
        $again += @('-Preview', $Preview, '-PreviewSize', $PreviewSize, '-PreviewPage', $PreviewPage)
        if ($PreviewRenderScale) { $again += @('-PreviewRenderScale', $PreviewRenderScale) }
        if ($PreviewFlipCover) { $again += @('-PreviewFlipCover', $PreviewFlipCover) }
    }
    if ($Snapshot) {
        $again += @('-Snapshot', $Snapshot, '-SnapshotScale', $SnapshotScale, '-SnapshotWidth', $SnapshotWidth, '-SnapshotHeight', $SnapshotHeight)
        if ($SnapshotLang) { $again += @('-SnapshotLang', $SnapshotLang) }
        if ($SnapshotSettings) { $again += @('-SnapshotSettings', $SnapshotSettings) }
        if ($SnapshotExe) { $again += @('-SnapshotExe', $SnapshotExe) }
        if ($SnapshotWinBuild -gt 0) { $again += @('-SnapshotWinBuild', $SnapshotWinBuild) }
        if ($SnapshotDriver) { $again += @('-SnapshotDriver', $SnapshotDriver) }
        if ($SnapshotCard) { $again += @('-SnapshotCard', $SnapshotCard) }
        if ($SnapshotModsRoot) { $again += @('-SnapshotModsRoot', $SnapshotModsRoot) }
        if ($SnapshotLog) { $again += @('-SnapshotLog', $SnapshotLog) }
        if ($SnapshotUpdateBanner) { $again += @('-SnapshotUpdateBanner', $SnapshotUpdateBanner) }
    }
    if ($NoReport) { $again += '-NoReport' }
    if ($CloseAfter) { $again += @('-CloseAfter', $CloseAfter) }
    & $self @again
    exit $LASTEXITCODE
}

try {
    Add-Type -AssemblyName PresentationFramework, PresentationCore, WindowsBase
    try { Add-Type -AssemblyName System.Xaml } catch { }
} catch {
    Show-Fatal "The launcher window needs WPF (part of Windows), which could not be loaded: $($_.Exception.Message)`r`nPLAY_FRAMEGEN.cmd still works."
    exit 1
}

# ---- Background work (the window never waits) ------------------------------------------------------------------

# This PC, as the launch scripts read it. Runs in its own runspace; returns a hashtable.
$ReadPc = {
    param([string]$Scripts, [string]$Repo, [string]$SettingsFile, [string]$ExplicitExe = '', [int]$OverrideWinBuild = 0, [string]$OverrideDriver = '', [string]$OverrideCard = '', [bool]$Ram16 = $false, [string]$Mode = '', [string]$RunLog = '')
    $ErrorActionPreference = 'Continue'
    $o = @{ Dlss5 = $null; Checks = $false; GpuName = ''; DriverVersion = ''; WindowsBuild = 0; DriverAdvice = $null; CardMB = [int64]0; Card6BelowMB = 7000; Card8BelowMB = 10000; Card6ProfileOn = $false; NoDlss = $false; IsGtx16 = $false; NeedsHags = $true; AmdFsr4 = $false; IsIntel = $false; HasXess = $false; RamMB = [int64]0; CommitMB = [int64]0
        Hags = ''; Avx2 = ''; GameDir = ''; GameFrom = ''; GameTxtBad = ''; GameExeState = ''; GameExeBytes = [int64]0; TomlGame = ''; Dlss = $false; Fsr = $false; NeedsFsr = $false; D3d12 = $false
        Built = ''; BuiltPath = ''; BuiltFullPath = ''; Version = ''; CheckLines = @(); NvHeap = $null; Errors = @() }
    try { . (Join-Path $Scripts 'launch-checks.ps1'); $o.Checks = [bool](Get-Command Format-LaunchChecks -ErrorAction SilentlyContinue) }
    catch { $o.Errors += "launch-checks.ps1: $($_.Exception.Message)" }
    $o.PhysicalCores = 0
    if ($o.Checks -and $env:XIAOHU_AUTO_PROFILE -eq '1') { $o.PhysicalCores = Get-AutoProfileCores }
    if ($o.Checks) {
        if ($card6BelowMB -gt 0) { $o.Card6BelowMB = $card6BelowMB }
        $o.Card8BelowMB = $card8BelowMB
    }
    # The card and the folders the game takes: the lines in victory-settings.txt, else this window's environment.
    $said = $null; $adapter = ''; $cacheNamed = $env:VICTORY_CACHE_DIR; $slNamed = $env:VICTORY_STREAMLINE_DIR; $simVramFile = ''; $card6File = ''
    try {
        if ($o.Checks) {
            $said = Read-VictorySettingsMap $SettingsFile
            $first = { param([string[]]$Names) foreach ($n in $Names) { $v = "$($said[$n])".Trim(); if ($v) { return $v } } }
            $adapter = Get-NamedLine 'ADAPTER' $said
            $cacheNamed = Get-NamedLine 'CACHE_DIR' $said
            $v = & $first @('VICTORY_STREAMLINE_DIR', 'XIAOHU_DLSS_PATH'); if ($v) { $slNamed = $v }
            $simVramFile = "$(& $first @('XIAOHU_SIMULATE_VRAM_MB', 'VICTORY_SIMULATE_VRAM_MB'))"
            $card6File = "$(& $first @('XIAOHU_CARD6_PROFILE', 'VICTORY_CARD6_PROFILE'))"
        }
    } catch { }
    if ($o.Checks -and (Get-Command Test-Card6ProfileSwitch -ErrorAction SilentlyContinue)) {
        $o.Card6ProfileOn = [bool](Test-Card6ProfileSwitch $card6File)
    }
    if ($o.Checks) {
        try {
            $sel = if (Get-Command Get-SelectedCard -ErrorAction SilentlyContinue) { Get-SelectedCard $adapter } else { $null }
            if ($sel) {
                $o.GpuName = [string]$sel.Name
                $o.CardMB = [int64]$sel.DedicatedMB
                $o.DriverVersion = [string]$sel.DriverVersion
            } else {
                $o.GpuName = [string](Get-CardOwnMB $adapter -NameOnly)
                $o.CardMB = [int64](Get-CardOwnMB $adapter)
            }
            if ($simVramFile -and $o.CardMB -gt 0 -and (Get-Command Get-SimulatedVramMB -ErrorAction SilentlyContinue)) {
                $o.CardMB = Get-EffectiveCardMB $o.CardMB (Get-SimulatedVramMB $simVramFile)
            }
        } catch { }
    }
    if (-not $o.GpuName) {
        try {
            $vcPick = Get-CimInstance Win32_VideoController -OperationTimeoutSec 3 -ErrorAction Stop | Where-Object { $_.Name -match 'NVIDIA' } | Select-Object -First 1
            if ($vcPick) {
                $o.GpuName = [string]$vcPick.Name
                if (-not $o.DriverVersion) { $o.DriverVersion = [string]$vcPick.DriverVersion }
            }
        } catch { }
    }
    if ($OverrideCard) { $o.GpuName = $OverrideCard }
    if ($OverrideDriver) { $o.DriverVersion = $OverrideDriver }
    if ($o.Checks -and $o.GpuName) {
        if ($OverrideCard -or ($sel -and $sel.Name)) {
            $o.NoRtAdvice = Get-NoRtCardAdvice $o.GpuName
            $o.NoMeshAdvice = Get-NoMeshShaderAdvice $o.GpuName
        }
        $o.NoDlss = [bool](Test-CardWithoutDlss $o.GpuName)
        $o.AmdFsr4 = [bool](Test-AmdFsr4Card $o.GpuName)
        $o.IsGtx16 = [bool](Test-Gtx16Card $o.GpuName)
        $o.NeedsHags = [bool](Test-NeedsHags $o.GpuName)
        $o.IsIntel = [bool]((Get-Command Test-IntelCard -ErrorAction SilentlyContinue) -and (Test-IntelCard $o.GpuName))
        $o.VfgAuto = [bool](Test-VfgAutoCard $o.GpuName)
    }
    $xessDir = if ($env:XIAOHU_XESS_PATH) { $env:XIAOHU_XESS_PATH } elseif ($env:VICTORY_XESS_PATH) { $env:VICTORY_XESS_PATH } else { Join-Path $Repo 'xess' }
    $o.HasXess = Test-Path -LiteralPath (Join-Path $xessDir 'libxess.dll') -PathType Leaf

    # The game folder, as play-gta6-framegen.ps1 finds it: game_dir.txt, then near this folder, then two levels of
    # every drive.
    function Test-GameDir([string]$d) {
        try {
            if (-not $d -or -not (Test-Path -LiteralPath (Join-Path $d 'game_scarlett_master.exe'))) { return $false }
            return (Test-Path -LiteralPath (Join-Path $d 'shaders.rpf')) -or (Test-Path -LiteralPath (Join-Path $d 'MicrosoftGame.config'))
        } catch { return $false }
    }
    try {
        $txt = Join-Path $Repo 'game_dir.txt'
        if (Test-Path -LiteralPath $txt) {
            $first = Get-Content -LiteralPath $txt -Encoding UTF8 -TotalCount 1
            $d = if ($first) { "$first".Trim().Trim('"') } else { '' }
            if (Test-GameDir $d) { $o.GameDir = $d; $o.GameFrom = 'saved in game_dir.txt' } else { $o.GameTxtBad = $d }
        }
        if (-not $o.GameDir) {
            $up = Split-Path $Repo -Parent
            for ($i = 0; $i -lt 3 -and $up -and -not $o.GameDir; $i++) {
                if (Test-GameDir $up) { $o.GameDir = $up; break }
                foreach ($c in @(Get-ChildItem -LiteralPath $up -Directory -ErrorAction SilentlyContinue)) { if (Test-GameDir $c.FullName) { $o.GameDir = $c.FullName; break } }
                $up = Split-Path $up -Parent
            }
            if ($o.GameDir) { $o.GameFrom = 'found near this folder (each start finds it again)' }
        }
        if (-not $o.GameDir) {
            foreach ($drive in (Get-PSDrive -PSProvider FileSystem | Where-Object { $null -ne $_.Free })) {
                $cands = @(Get-ChildItem -LiteralPath $drive.Root -Directory -ErrorAction SilentlyContinue)
                $cands += @($cands | ForEach-Object { Get-ChildItem -LiteralPath $_.FullName -Directory -ErrorAction SilentlyContinue })
                foreach ($c in $cands) { if (Test-GameDir $c.FullName) { $o.GameDir = $c.FullName; break } }
                if ($o.GameDir) { $o.GameFrom = "found in $($drive.Root) (each start looks again; Browse saves it)"; break }
            }
        }
        $toml = Join-Path $Repo 'victory.toml'
        if (Test-Path -LiteralPath $toml) {
            foreach ($line in [IO.File]::ReadAllLines($toml)) {
                if ($line -match "^\s*game_dir\s*=\s*['""]([^'""]+)['""]") { if (Test-GameDir $Matches[1]) { $o.TomlGame = $Matches[1] }; break }
            }
        }
        if ($o.GameDir -and (Get-Command Get-GameExeHealth -ErrorAction SilentlyContinue)) {
            $ge = Get-GameExeHealth $o.GameDir
            $o.GameExeState = [string]$ge.State
            $o.GameExeBytes = [int64]$ge.Bytes
        }
    } catch { $o.Errors += "game folder: $($_.Exception.Message)" }

    if ($o.Checks) {
        try {
            $r = Get-LaunchReadings $o.GameDir (Get-CacheDir $cacheNamed $Repo $said)
            $o.WindowsBuild = if ($OverrideWinBuild -gt 0) { $OverrideWinBuild } else { [int]$r.WindowsBuild }
            $r.WindowsBuild = $o.WindowsBuild
            if (Get-Command Get-NvidiaDriverAdvice -ErrorAction SilentlyContinue) {
                $o.DriverAdvice = Get-NvidiaDriverAdvice $o.WindowsBuild $o.GpuName $o.DriverVersion
                $r.DriverAdvice = $o.DriverAdvice
            }
            $o.RamMB = [int64]$r.RamMB; $o.CommitMB = [int64]$r.CommitMB; $o.Hags = [string]$r.Hags
            $small = $o.CardMB -gt 0 -and $o.CardMB -lt $card8BelowMB
            # Frame generation of the mode chosen before, else of the one this PC will be given.
            $fgHere = if ($Mode) { $Mode -notin '2', '16' } else { -not ($o.RamMB -gt 0 -and $o.RamMB -lt $ram16BelowMB) }
            if ((Read-VictorySettingsMap $SettingsFile)['VICTORY_MENU_FRAMEGEN'] -eq '0') { $fgHere = $false }
            $o.CheckLines = @(Format-LaunchChecks $r $fgHere $o.CardMB $small '(the launcher turns it on by itself)' ([bool]$o.Card6ProfileOn) ([bool]$o.NeedsHags))
        } catch { $o.Errors += "readings: $($_.Exception.Message)" }
    }
    if (-not $o.RamMB) { try { $o.RamMB = [int64]((Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 3 -ErrorAction Stop).TotalPhysicalMemory / 1MB) } catch { } }

    # AVX2: PowerShell 7 answers itself; else scripts\cpu-check.ps1 (exit 3: none), as play-foxhound.ps1 runs it.
    try {
        $t = [Type]::GetType('System.Runtime.Intrinsics.X86.Avx2')
        if ($t -and $t.GetProperty('IsSupported').GetValue($null)) { $o.Avx2 = 'yes' }
        else {
            $exe = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
            $psi = New-Object Diagnostics.ProcessStartInfo($exe, "-NoProfile -ExecutionPolicy Bypass -File `"$(Join-Path $Scripts 'cpu-check.ps1')`"")
            $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.RedirectStandardOutput = $true
            $p = [Diagnostics.Process]::Start($psi)
            $null = $p.StandardOutput.ReadToEnd()
            if ($p.WaitForExit(20000)) { $o.Avx2 = if ($p.ExitCode -eq 3) { 'no' } else { 'ok' } }
        }
    } catch { }

    $sl = if ($o.Checks -and (Get-Command Get-DlssDir -ErrorAction SilentlyContinue)) { Get-DlssDir $Repo $slNamed }
        elseif ($slNamed) { $slNamed }
        else { Join-Path $Repo 'nvidia-sdk\Streamline\bin\x64' }
    $o.Dlss = if ($o.Checks -and (Get-Command Test-DlssFiles -ErrorAction SilentlyContinue)) { Test-DlssFiles $sl }
        else { (Test-Path -LiteralPath (Join-Path $sl 'nvngx_dlss.dll')) -or (Test-Path -LiteralPath (Join-Path $sl 'sl.interposer.dll')) }
    if ($o.Checks) { try { $o.Vfg = [bool](Test-VfgFiles (Get-VfgDir $Repo)) } catch { } }
    if ($o.Checks -and -not $o.NoDlss) {
        try {
            $said5 = $null
            try { $said5 = Read-Dlss5Answer (Get-Dlss5LogLines $RunLog) } catch { }
            $o.Dlss5 = Get-Dlss5State $Repo $o.DriverVersion $said5
        } catch { $o.Errors += "DLSS 5: $($_.Exception.Message)" }
    }
    $o.NeedsFsr = if ($o.Checks -and $o.GpuName -and (Get-Command Test-NeedsFsrFiles -ErrorAction SilentlyContinue)) {
        [bool](Test-NeedsFsrFiles $o.GpuName 'auto')
    } else { [bool]$o.NoDlss }
    if ($o.Checks -and (Get-Command Test-FsrFiles -ErrorAction SilentlyContinue)) {
        try {
            $fsrDir = Get-FsrDir $Repo -IncludeUpscaler:([bool]$o.NoDlss)
            if ($o.NoDlss -and (Get-Command Test-PcFsrFiles -ErrorAction SilentlyContinue)) { $o.Fsr = [bool](Test-PcFsrFiles $fsrDir) }
            else { $o.Fsr = [bool](Test-FsrFiles $fsrDir) }
        } catch { }
    }
    $exePath = if ($ExplicitExe -and (Test-Path -LiteralPath $ExplicitExe -PathType Leaf)) { $ExplicitExe }
        elseif ($o.Checks -and (Get-Command Resolve-XiaohuExe -ErrorAction SilentlyContinue)) { Resolve-XiaohuExe $Repo 'release' }
        else { '' }
    if (-not $exePath) {
        $v1 = Join-Path $Repo 'target\release\victory.exe'
        $v2 = Join-Path $Repo 'bin\victory.exe'
        $exePath = if (Test-Path -LiteralPath $v1) { $v1 } elseif (Test-Path -LiteralPath $v2) { $v2 } else { '' }
    }
    $o.BuiltFullPath = $exePath
    $o.D3d12 = ($exePath -and (Test-Path -LiteralPath (Join-Path (Split-Path -Parent $exePath) 'D3D12\D3D12Core.dll') -PathType Leaf)) -or
        (Test-Path -LiteralPath (Join-Path $Repo 'target\release\D3D12\D3D12Core.dll') -PathType Leaf) -or
        (Test-Path -LiteralPath (Join-Path $Repo 'D3D12\D3D12Core.dll') -PathType Leaf) -or
        (Test-Path -LiteralPath (Join-Path $Repo 'bin\D3D12\D3D12Core.dll') -PathType Leaf)
    if ($exePath -and (Test-Path -LiteralPath $exePath)) {
        $o.Built = (Get-Item -LiteralPath $exePath).LastWriteTime.ToString('d MMM yyyy, HH:mm', [Globalization.CultureInfo]::InvariantCulture)
        $o.BuiltPath = if ($exePath.StartsWith($Repo, [StringComparison]::OrdinalIgnoreCase)) { $exePath.Substring($Repo.Length).TrimStart('\') } else { [IO.Path]::GetFileName($exePath) }
    }
    if ($o.Checks -and (Get-Command Get-MissingRuntimeLine -ErrorAction SilentlyContinue)) {
        $exeDir = if ($exePath) { Split-Path -Parent $exePath } else { '' }
        $noRuntime = Get-MissingRuntimeLine $exeDir
        if (-not $noRuntime -and -not $o.NoDlss) { $noRuntime = Get-OldRuntimeLine $exeDir }
        if ($noRuntime) { $o.CheckLines = @($noRuntime) + @($o.CheckLines) }
    }
    if ($o.Checks -and (Get-Command Get-NvidiaShaderHeapStatus -ErrorAction SilentlyContinue)) {
        try {
            $nvExe = $exePath
            if ($nvExe -and (Get-Command Test-StablePathEnabled -ErrorAction SilentlyContinue) -and (Test-StablePathEnabled -Repo $Repo) -and (Get-Command Get-StableExe -ErrorAction SilentlyContinue)) {
                $nvExe = Get-StableExe $nvExe $Repo
            }
            $o.NvHeap = Get-NvidiaShaderHeapStatus -VictoryExe $nvExe -GpuName $o.GpuName -CardMB $o.CardMB
            if ($o.NvHeap -and $o.NvHeap.NeedsFix -and $o.NvHeap.Detail) {
                $o.CheckLines = @($o.CheckLines) + @([string]$o.NvHeap.Detail)
            }
        } catch { }
    }

    # Xiaohu version label (from VERSION: git describe inside a checkout; manifest release date in a release folder).
    if ($o.Checks -and (Get-Command Get-XiaohuBadgeText -ErrorAction SilentlyContinue)) {
        $o.Version = Get-XiaohuBadgeText $Repo
    } else {
        $o.Version = 'Xiaohu'
    }
    $o.ShaderStatus = $null
    if ($o.Checks -and (Get-Command Get-ShaderCacheStatus -ErrorAction SilentlyContinue)) {
        try { $o.ShaderStatus = Get-ShaderCacheStatus -Repo $Repo -SettingsFile $SettingsFile -CacheNamed $cacheNamed -Ram16:$Ram16 -GpuName $o.GpuName } catch { }
    }
    $o.CacheSsd = @{ IsSsd = $false; Reason = 'unknown drive' }
    if ($o.Checks -and (Get-Command Get-CacheDriveSsdStatus -ErrorAction SilentlyContinue)) {
        try {
            $pipeCacheDir = if ($env:XIAOHU_PIPELINE_CACHE_DIR -and "$($env:XIAOHU_PIPELINE_CACHE_DIR)".Trim()) {
                "$($env:XIAOHU_PIPELINE_CACHE_DIR)".Trim()
            } elseif ($env:VICTORY_PIPELINE_CACHE_DIR -and "$($env:VICTORY_PIPELINE_CACHE_DIR)".Trim()) {
                "$($env:VICTORY_PIPELINE_CACHE_DIR)".Trim()
            } elseif ($o.ShaderStatus -and $o.ShaderStatus.CacheDir) {
                Join-Path $o.ShaderStatus.CacheDir 'pipelines'
            } else {
                Join-Path (Get-CacheDir $cacheNamed $Repo $said) 'pipelines'
            }
            $o.CacheSsd = Get-CacheDriveSsdStatus $pipeCacheDir
        } catch { }
    }
    return $o
}

# Fast (<50 ms) shader cache status check via scripts\launch-checks.ps1 and `victory.exe shader-key`.
$ReadShaders = {
    param([string]$Scripts, [string]$Repo, [string]$SettingsFile, [bool]$Ram16 = $false, [string]$GpuName = '')
    $ErrorActionPreference = 'Continue'
    try {
        . (Join-Path $Scripts 'launch-checks.ps1')
        if (Get-Command Get-ShaderCacheStatus -ErrorAction SilentlyContinue) {
            return Get-ShaderCacheStatus -Repo $Repo -SettingsFile $SettingsFile -Ram16:$Ram16 -GpuName $GpuName
        }
    } catch { }
    return $null
}

# Calls `victory.exe settings-schema` hidden (CreateNoWindow = true, UseShellExecute = false) once at start.
$ReadF1Schema = {
    param([string]$ExePath, [string]$Repo, [string]$Brand = 'Xiaohu')
    $ErrorActionPreference = 'Continue'
    if (-not $ExePath -or -not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
        $b = if ($Brand) { $Brand } else { 'Xiaohu' }
        return @{ Ok = $false; Json = ''; Error = "victory.exe was not found yet (build or extract $b first)." }
    }
    try {
        $psi = New-Object Diagnostics.ProcessStartInfo($ExePath, 'settings-schema')
        $psi.WorkingDirectory = $Repo
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.StandardOutputEncoding = [Text.Encoding]::UTF8
        $p = [Diagnostics.Process]::Start($psi)
        $outTask = $p.StandardOutput.ReadToEndAsync()
        $errTask = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(10000)) {
            try { $p.Kill() } catch { }
            return @{ Ok = $false; Json = ''; Error = 'victory.exe settings-schema timed out.' }
        }
        $stdout = $outTask.Result
        $stderr = $errTask.Result
        if ($p.ExitCode -ne 0) {
            try {
                . (Join-Path $Repo 'scripts\launch-checks.ps1')
                $advice = Get-ExitCodeAdvice $p.ExitCode (Split-Path -Parent $ExePath)
                if ($advice) { return @{ Ok = $false; Json = ''; Error = $advice } }
            } catch { }
            $why = if ($stderr -and $stderr.Trim()) { $stderr.Trim() } else { "exit code $($p.ExitCode)" }
            return @{ Ok = $false; Json = ''; Error = "victory.exe settings-schema failed ($why)." }
        }
        return @{ Ok = $true; Json = $stdout; Error = '' }
    } catch {
        return @{ Ok = $false; Json = ''; Error = "Could not query victory.exe settings-schema: $($_.Exception.Message)" }
    }
}

# scripts\report.ps1 run as REPORT.cmd runs it (VICTORY_REPORT_DETAILS=1 unless set; pwsh where there is one); its
# text returned. $Extra: '-NoSave' for the self-test (no file, no clipboard).
$RunReport = {
    param([string]$Shell, [string]$Ps1, [string]$Extra)
    $psi = New-Object Diagnostics.ProcessStartInfo($Shell, "-NoProfile -ExecutionPolicy Bypass -File `"$Ps1`" -Utf8 $Extra")
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = New-Object Text.UTF8Encoding($false)
    $psi.WorkingDirectory = Split-Path (Split-Path $Ps1 -Parent) -Parent
    if (-not $env:VICTORY_REPORT_DETAILS) { $psi.EnvironmentVariables['VICTORY_REPORT_DETAILS'] = '1' }
    $p = [Diagnostics.Process]::Start($psi)
    $out = $p.StandardOutput.ReadToEndAsync(); $err = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit(240000)) { try { $p.Kill() } catch { }; return @{ Out = $out.Result; Err = 'The report took over 4 minutes and was stopped.'; Code = -1 } }
    return @{ Out = $out.Result; Err = $err.Result; Code = $p.ExitCode }
}

# Runs Fix-NVIDIA-ShaderHeap.cmd -MB <TargetMB> [-Exe <ExePath>] -NoPause in the background (triggers UAC once, applies --mb <TargetMB>, verifies).
$RunNvHeapFix = {
    param([string]$CmdPath, [string]$Repo, [int]$TargetMB = 2048, [string]$ExePath = '')
    $ErrorActionPreference = 'Continue'
    try {
        $mbArg = if ($TargetMB -eq 1024) { 1024 } else { 2048 }
        $exeArg = if ($ExePath) { " -Exe `"$ExePath`"" } else { '' }
        $psi = New-Object Diagnostics.ProcessStartInfo($env:ComSpec, "/c `"`"$CmdPath`" -MB $mbArg$exeArg -NoPause`"")
        $psi.WorkingDirectory = $Repo
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $p = [Diagnostics.Process]::Start($psi)
        $out = $p.StandardOutput.ReadToEndAsync()
        $err = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(120000)) {
            try { $p.Kill() } catch { }
            return @{ Ok = $false; Code = -1; Output = 'Timed out waiting for Fix-NVIDIA-ShaderHeap.cmd.' }
        }
        $text = ("$($out.Result)`n$($err.Result)").Trim()
        return @{ Ok = ($p.ExitCode -eq 0); Code = $p.ExitCode; Output = $text }
    } catch {
        return @{ Ok = $false; Code = -1; Output = $_.Exception.Message }
    }
}

# Checks the player's DLSS 5 file and copies it into its folder (launch-checks.ps1 Import-Dlss5File).
$RunDlss5Import = {
    param([string]$Scripts, [string]$Repo, [string]$Source)
    try { . (Join-Path $Scripts 'launch-checks.ps1'); return Import-Dlss5File $Source $Repo }
    catch { return @{ Ok = $false; Text = $_.Exception.Message } }
}

# Spawns an SDK helper .cmd (Get-NVIDIA-DLSS.cmd, Get-AMD-FSR.cmd, Get-D3D12.cmd, Get-NVIDIA-VFG.cmd)
# in its own visible console window and waits for it to exit so This PC can refresh automatically.
$RunSdkCmd = {
    param([string]$CmdPath, [string]$Repo, [string]$Label, [string]$ButtonName)
    $ErrorActionPreference = 'Continue'
    try {
        # (As Start-CmdWindow; this block runs on its own, without the functions here.)
        $psi = New-Object Diagnostics.ProcessStartInfo($env:ComSpec, "/c `"`"$CmdPath`"`"")
        $psi.WorkingDirectory = $Repo; $psi.UseShellExecute = $true
        $p = [Diagnostics.Process]::Start($psi)
        $p.WaitForExit()
        return @{ Ok = ($p.ExitCode -eq 0); Code = $p.ExitCode; Error = ''; Label = $Label; ButtonName = $ButtonName }
    } catch {
        return @{ Ok = $false; Code = -1; Error = $_.Exception.Message; Label = $Label; ButtonName = $ButtonName }
    }
}

# Runs `victory.exe import-save <chosen>` in the background and returns stdout/stderr and exit code.
$RunImportSave = {
    param([string]$ExePath, [string]$SourcePath, [string]$Repo, [string]$GameDir, [string]$DataDir)
    $ErrorActionPreference = 'Continue'
    try {
        $safe = "$SourcePath".TrimEnd('\')
        if ($safe -match '^[A-Za-z]:$') { $safe += '\\' }
        $psi = New-Object Diagnostics.ProcessStartInfo($ExePath, "import-save `"$safe`"")
        $psi.WorkingDirectory = $Repo
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        # Its manifest says which folder of saves the game will look in.
        if ($GameDir) {
            $psi.EnvironmentVariables['XIAOHU_GAME_DIR'] = $GameDir
            $psi.EnvironmentVariables['VICTORY_GAME_DIR'] = $GameDir
        }
        # Into the folder a start hands to the game, also where the program by itself would take another.
        if ($DataDir) { $psi.EnvironmentVariables['XIAOHU_DATA_DIR'] = $DataDir }
        # Paths, and the answers in the player's language.
        $psi.StandardOutputEncoding = [Text.Encoding]::UTF8
        $psi.StandardErrorEncoding = [Text.Encoding]::UTF8
        $p = [Diagnostics.Process]::Start($psi)
        $out = $p.StandardOutput.ReadToEndAsync()
        $err = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(120000)) {
            try { $p.Kill() } catch { }
            return @{ Ok = $false; Code = -1; Output = 'Timed out waiting for victory.exe import-save.' }
        }
        $text = ("$($out.Result)`n$($err.Result)").Trim()
        return @{ Ok = ($p.ExitCode -eq 0); Code = $p.ExitCode; Output = $text }
    } catch {
        return @{ Ok = $false; Code = -1; Output = $_.Exception.Message }
    }
}

# Checks the latest GitHub release in the background (generic User-Agent only, never blocks UI).
$RunUpdateCheck = {
    param([string]$LocalVersion, [string]$ApiUrl, [string]$UserAgent)
    $ErrorActionPreference = 'Continue'
    try {
        return Invoke-CheckReleaseUpdate -LocalVersion $LocalVersion -ApiUrl $ApiUrl -UserAgent $UserAgent
    } catch {
        return @{ Ok = $false; Offline = $true; HasUpdate = $false; UpToDate = $false; Error = "Could not check for updates: $($_.Exception.Message)" }
    }
}

# Downloads, verifies Ed25519 signatures, extracts, and installs an update in the background with live progress.
$RunUpdateApply = {
    param([string]$InstallDir, [hashtable]$UpdateInfo, [int]$LauncherPid, [string]$GameDir, $SyncProgress)
    $ErrorActionPreference = 'Continue'
    try {
        $onProg = {
            param([string]$stage, [int]$pct, [string]$text)
            if ($null -ne $SyncProgress) {
                $SyncProgress['Stage'] = $stage
                $SyncProgress['Pct'] = $pct
                $SyncProgress['Text'] = $text
            }
        }
        return Invoke-PrepareAndApplyUpdate -InstallDir $InstallDir -UpdateInfo $UpdateInfo -LauncherPid $LauncherPid -GameRunning $false -GameDir $GameDir -OnProgress $onProg
    } catch {
        return @{ Ok = $false; Refused = $false; Stage = 'error'; Error = "Update failed: $($_.Exception.Message)" }
    }
}

$script:Jobs = New-Object System.Collections.ArrayList
function Start-Background([scriptblock]$Work, [object[]]$ArgList, [scriptblock]$Done, [string[]]$FunctionNames = @(), [hashtable]$Variables = $null) {
    $iss = [Management.Automation.Runspaces.InitialSessionState]::CreateDefault()
    try { $iss.ExecutionPolicy = [Microsoft.PowerShell.ExecutionPolicy]::Bypass } catch { }
    foreach ($fn in @($FunctionNames)) {
        if (-not $fn) { continue }
        $cmd = Get-Command -Name $fn -CommandType Function -ErrorAction SilentlyContinue
        if ($cmd) {
            $iss.Commands.Add((New-Object Management.Automation.Runspaces.SessionStateFunctionEntry($fn, $cmd.Definition)))
        }
    }
    if ($null -ne $Variables) {
        foreach ($vk in $Variables.Keys) {
            $iss.Variables.Add((New-Object Management.Automation.Runspaces.SessionStateVariableEntry($vk, $Variables[$vk], '')))
        }
    }
    $rs = [Management.Automation.Runspaces.RunspaceFactory]::CreateRunspace($iss)
    $rs.Open()
    $ps = [PowerShell]::Create()
    $ps.Runspace = $rs
    [void]$ps.AddScript($Work.ToString())
    foreach ($a in $ArgList) { [void]$ps.AddArgument($a) }
    [void]$script:Jobs.Add(@{ Ps = $ps; Rs = $rs; Handle = $ps.BeginInvoke(); Done = $Done })
    if ($script:JobTimer -and -not $script:JobTimer.IsEnabled) { $script:JobTimer.Start() }
}
# Finished work handed to its Done block, on the window's thread.
function Invoke-JobPump {
    foreach ($j in @($script:Jobs)) {
        if (-not $j.Handle.IsCompleted) { continue }
        $script:Jobs.Remove($j)
        $result = $null; $err = $null
        try {
            $out = $j.Ps.EndInvoke($j.Handle)
            # (A hashtable: PowerShell hands it over unwrapped; .BaseObject on it would be a key lookup.)
            if ($out -and $out.Count) { $result = $out[0] }
        } catch { $err = $_.Exception.Message }
        try { $j.Ps.Dispose(); $j.Rs.Dispose() } catch { }
        try { & $j.Done $result $err } catch { Set-Status "Something went wrong: $($_.Exception.Message)" }
    }
}
function Wait-Background([int]$Seconds) {
    $end = (Get-Date).AddSeconds($Seconds)
    while ($script:Jobs.Count -and (Get-Date) -lt $end) { Start-Sleep -Milliseconds 100; Invoke-JobPump }
    return $script:Jobs.Count -eq 0
}

# ---- The window -------------------------------------------------------------------------------------------------

function ConvertTo-XmlText([string]$s) { [Security.SecurityElement]::Escape($s) }

function New-ModeCardXaml($m) {
    $pill = switch ($m.Kind) { 'rec' { 'PillAccent' } 'hot' { 'PillHot' } default { 'Pill' } }
    $tag = if ($m.Tag) { "<Border Style=`"{StaticResource $pill}`" Margin=`"0,9,8,0`"><TextBlock Text=`"$(ConvertTo-XmlText $m.Tag)`" Style=`"{StaticResource PillText}`"/></Border>" } else { '' }
    $size = if ($m.Num.Length -gt 1) { '15' } else { '18' }
    @"
<RadioButton x:Name="Mode$($m.Id)" Style="{StaticResource ModeCard}" Tag="$($m.Id)" AutomationProperties.Name="$(ConvertTo-XmlText "Mode $($m.Num): $($m.Title). $($m.Sub)")">
  <Grid>
    <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
    <Border x:Name="Badge$($m.Id)" Width="44" Height="44" CornerRadius="12" Background="#1D2434" VerticalAlignment="Top">
      <TextBlock x:Name="BadgeText$($m.Id)" Text="$($m.Num)" FontSize="$size" FontWeight="Bold" HorizontalAlignment="Center" VerticalAlignment="Center" Foreground="#E9ECF2"/>
    </Border>
    <StackPanel Grid.Column="1" Margin="16,1,0,0">
      <TextBlock Text="$(ConvertTo-XmlText $m.Title)" FontSize="15.5" FontWeight="SemiBold" Foreground="#F4F7FC" TextWrapping="Wrap"/>
      <TextBlock Text="$(ConvertTo-XmlText $m.Sub)" Foreground="#93A0B6" FontSize="13" TextWrapping="Wrap" Margin="0,4,0,0"/>
      <WrapPanel>
        $tag
        <Border x:Name="ForPc$($m.Id)" Style="{StaticResource PillOk}" Margin="0,9,8,0" Visibility="Collapsed"><TextBlock Text="FOR THIS PC" Style="{StaticResource PillText}"/></Border>
      </WrapPanel>
    </StackPanel>
  </Grid>
</RadioButton>
"@
}

$SysRows = @(
    @{ Id = 'Gpu'; Label = 'GRAPHICS CARD' }
    @{ Id = 'NvHeap'; Label = 'NVIDIA SHADER HEAP' }
    @{ Id = 'Ram'; Label = 'MEMORY (RAM)' }
    @{ Id = 'Hags'; Label = 'GPU SCHEDULING (HAGS)' }
    @{ Id = 'Cpu'; Label = 'PROCESSOR (AVX2)' }
    @{ Id = 'Game'; Label = 'GAME FOLDER' }
    @{ Id = 'Dlss'; Label = 'DLSS / FSR FILES' }
    @{ Id = 'Dlss5'; Label = 'DLSS 5 (YOUR OWN FILE)' }
    @{ Id = 'D3d12'; Label = 'D3D12 AGILITY SDK' }
    @{ Id = 'Built'; Label = $(if ($script:XiaohuVersion) { "XIAOHU v$($script:XiaohuVersion) ENGINE" } else { 'XIAOHU ENGINE' }) }
)
function New-SysRowXaml($r) {
    $extra = ''
    if ($r.Id -eq 'Gpu') {
        $extra = '<WrapPanel x:Name="Card6Actions" Margin="0,8,0,0" Visibility="Collapsed"><Button x:Name="Card6ApplyBtn" Style="{StaticResource AccentBtn}" Content="Apply 6 GB VRAM profile" Padding="12,5" AutomationProperties.Name="Apply 6 GB VRAM profile" ToolTip="Opt-in 6 GB card profile: Series S 1080p, ray tracing off, frame generation off, Texture Detail 1 level down, stream budget 2500 MB, Performance scale (0.5)"/></WrapPanel>'
    } elseif ($r.Id -eq 'Game') {
        $extra = '<WrapPanel Margin="0,8,0,0"><Button x:Name="GameBrowse" Content="Browse..." Padding="12,5" ToolTip="Pick game_scarlett_master.exe in your game folder; saved in game_dir.txt"/><Button x:Name="GameOpen" Style="{StaticResource GhostBtn}" Content="Open folder" Padding="10,5" Margin="6,0,0,0" IsEnabled="False"/></WrapPanel>'
    } elseif ($r.Id -eq 'Dlss') {
        $extra = '<WrapPanel x:Name="SdkActions" Margin="0,8,0,0" Visibility="Collapsed"><Button x:Name="DlssGet" Style="{StaticResource AccentBtn}" Content="Get NVIDIA DLSS" Padding="12,5" Margin="0,0,6,6" Visibility="Collapsed" ToolTip="Run Get-NVIDIA-DLSS.cmd to download NVIDIA Streamline and DLSS files (about 70 MB, once)"/><Button x:Name="FsrGet" Style="{StaticResource AccentBtn}" Content="Get AMD FSR" Padding="12,5" Margin="0,0,6,6" Visibility="Collapsed" ToolTip="Run Get-AMD-FSR.cmd to download AMD FidelityFX FSR 3 / FSR 4 files (about 85 MB, once)"/><Button x:Name="VfgGet" Content="Get NVIDIA VFG" Padding="12,5" Margin="0,0,6,6" Visibility="Collapsed" ToolTip="Run Get-NVIDIA-VFG.cmd to fetch optional NVIDIA VFG files (about 210 MB, once; Ada/Blackwell only)"/></WrapPanel>'
    } elseif ($r.Id -eq 'Dlss5') {
        $extra = '<WrapPanel x:Name="Dlss5Actions" Margin="0,8,0,0" Visibility="Collapsed"><Button x:Name="Dlss5Pick" Content="DLSS 5: use your own file..." Padding="12,5" Margin="0,0,6,6" ToolTip="Pick your own nvngx_dlssnr.dll. It is checked for NVIDIA''s signature and copied into nvidia-sdk\DLSS5 in this folder; updates of the launcher leave it there"/><Button x:Name="Dlss5Open" Style="{StaticResource GhostBtn}" Content="Open folder" Padding="10,5" Margin="0,0,6,6" ToolTip="Open nvidia-sdk\DLSS5 in this folder"/></WrapPanel>'
    } elseif ($r.Id -eq 'D3d12') {
        $extra = '<WrapPanel x:Name="D3d12Actions" Margin="0,8,0,0" Visibility="Collapsed"><Button x:Name="D3d12Get" Style="{StaticResource AccentBtn}" Content="Get D3D12" Padding="12,5" ToolTip="Run Get-D3D12.cmd to download Microsoft Direct3D 12 Agility SDK (D3D12Core.dll, about 25 MB, once)"/></WrapPanel>'
    } elseif ($r.Id -eq 'NvHeap') {
        $extra = '<WrapPanel x:Name="NvHeapActions" Margin="0,8,0,0" Visibility="Collapsed"><Button x:Name="NvHeapFixBtn" Style="{StaticResource AccentBtn}" Content="Fix Shader Heap (2 GB)" Padding="12,5" AutomationProperties.Name="Fix Shader Heap (2 GB)" ToolTip="Run Fix-NVIDIA-ShaderHeap.cmd (UAC prompt) to set the NVIDIA driver shader heap to 2048 MiB and prevent 0x887A0005 crashes"/></WrapPanel>'
    }
    @"
<Grid Margin="0,0,0,14">
  <Grid.ColumnDefinitions><ColumnDefinition Width="20"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
  <Ellipse x:Name="Dot$($r.Id)" Width="10" Height="10" Fill="#4A5266" VerticalAlignment="Top" HorizontalAlignment="Left" Margin="0,5,0,0"/>
  <StackPanel Grid.Column="1">
    <TextBlock Text="$(ConvertTo-XmlText $r.Label)" Style="{StaticResource Caps}"/>
    <TextBlock x:Name="Val$($r.Id)" Text="reading..." TextWrapping="Wrap" FontWeight="SemiBold" Margin="0,2,0,0"/>
    <TextBlock x:Name="Sub$($r.Id)" Style="{StaticResource Muted}" TextWrapping="Wrap" FontSize="12.5" Visibility="Collapsed" Margin="0,2,0,0"/>
    $extra
  </StackPanel>
</Grid>
"@
}

$Presets = @(
    @{ Id = 'PresetCard6'; Text = '6 GB VRAM profile'; Line = 'XIAOHU_CARD6_PROFILE=1'; Tip = 'Opt-in 6 GB card bundle: Series S 1080p, ray tracing off, frame generation off, Texture Detail 1 level down, stream budget 2500 MB, Performance scale (0.5)' }
    @{ Id = 'PresetRam16'; Text = '16 GB RAM profile'; Line = 'VICTORY_RAM16_PROFILE=1'; Tip = 'Series S, frame generation off, lower memory caps, with every mode' }
)
$presetXaml = ($Presets | ForEach-Object { "<Button x:Name=`"$($_.Id)`" Content=`"$(ConvertTo-XmlText $_.Text)`" ToolTip=`"$(ConvertTo-XmlText "$($_.Line): $($_.Tip)")`" Margin=`"0,0,8,8`"/>" }) -join "`r`n"

$Xaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Title="@@LAUNCHER_TITLE@@" Width="1200" Height="800" MinWidth="720" MinHeight="460"
        WindowStartupLocation="CenterScreen" Background="#090C12" Foreground="#EEF2F8"
        FontFamily="Segoe UI" FontSize="14" UseLayoutRounding="True" SnapsToDevicePixels="True" ResizeMode="CanResize">
  <WindowChrome.WindowChrome>
    <WindowChrome CaptionHeight="54" ResizeBorderThickness="6" CornerRadius="0" GlassFrameThickness="0,0,0,1" UseAeroCaptionButtons="False"/>
  </WindowChrome.WindowChrome>
  <Border x:Name="RootBorder" Background="#090C12" BorderBrush="#1F2738" BorderThickness="1"
          TextElement.Foreground="#EEF2F8" TextElement.FontFamily="Segoe UI" TextElement.FontSize="14">
    <Border.Resources>
      <!-- Text -->
      <Style x:Key="H1" TargetType="TextBlock"><Setter Property="FontSize" Value="24"/><Setter Property="FontWeight" Value="Bold"/><Setter Property="Foreground" Value="#F8FAFC"/></Style>
      <Style x:Key="H2" TargetType="TextBlock"><Setter Property="FontSize" Value="16.5"/><Setter Property="FontWeight" Value="SemiBold"/><Setter Property="Foreground" Value="#F4F7FC"/></Style>
      <Style x:Key="Muted" TargetType="TextBlock"><Setter Property="Foreground" Value="#93A0B6"/><Setter Property="TextWrapping" Value="Wrap"/></Style>
      <Style x:Key="Caps" TargetType="TextBlock"><Setter Property="FontSize" Value="11"/><Setter Property="FontWeight" Value="Bold"/><Setter Property="Foreground" Value="#738098"/></Style>
      <Style x:Key="PillText" TargetType="TextBlock"><Setter Property="FontSize" Value="10.5"/><Setter Property="FontWeight" Value="Bold"/></Style>
      <!-- Surfaces -->
      <Style x:Key="Card" TargetType="Border"><Setter Property="Background" Value="#121722"/><Setter Property="BorderBrush" Value="#1F2738"/><Setter Property="BorderThickness" Value="1"/><Setter Property="CornerRadius" Value="16"/><Setter Property="Padding" Value="20,18"/></Style>
      <Style x:Key="AccentCard" TargetType="Border" BasedOn="{StaticResource Card}"><Setter Property="Background" Value="#1A150D"/><Setter Property="BorderBrush" Value="#5C4114"/></Style>
      <Style x:Key="WarnCard" TargetType="Border" BasedOn="{StaticResource Card}"><Setter Property="Background" Value="#211B11"/><Setter Property="BorderBrush" Value="#5A4520"/><Setter Property="Padding" Value="15,11"/></Style>
      <Style x:Key="Pill" TargetType="Border"><Setter Property="CornerRadius" Value="6"/><Setter Property="Padding" Value="8,2.5"/><Setter Property="Background" Value="#1D2434"/><Setter Property="TextElement.Foreground" Value="#B9C4D8"/></Style>
      <Style x:Key="PillAccent" TargetType="Border" BasedOn="{StaticResource Pill}"><Setter Property="Background" Value="#33250C"/><Setter Property="TextElement.Foreground" Value="#FCD34D"/></Style>
      <Style x:Key="PillHot" TargetType="Border" BasedOn="{StaticResource Pill}"><Setter Property="Background" Value="#332116"/><Setter Property="TextElement.Foreground" Value="#FDBA74"/></Style>
      <Style x:Key="PillOk" TargetType="Border" BasedOn="{StaticResource Pill}"><Setter Property="Background" Value="#112E22"/><Setter Property="TextElement.Foreground" Value="#6EE7B7"/></Style>
      <Style x:Key="PillWarn" TargetType="Border" BasedOn="{StaticResource Pill}"><Setter Property="Background" Value="#362811"/><Setter Property="TextElement.Foreground" Value="#FCD34D"/></Style>
      <!-- Scroll bars and viewers -->
      <Style x:Key="ScrollThumb" TargetType="Thumb">
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Thumb">
          <Border x:Name="T" CornerRadius="4" Background="#32394A" Margin="2"/>
          <ControlTemplate.Triggers><Trigger Property="IsMouseOver" Value="True"><Setter TargetName="T" Property="Background" Value="#49536B"/></Trigger>
            <Trigger Property="IsDragging" Value="True"><Setter TargetName="T" Property="Background" Value="#F59E0B"/></Trigger></ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style TargetType="ScrollBar">
        <Setter Property="Width" Value="12"/><Setter Property="MinWidth" Value="12"/><Setter Property="Background" Value="Transparent"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ScrollBar">
          <Track x:Name="PART_Track" Orientation="Vertical" IsDirectionReversed="True"><Track.Thumb><Thumb Style="{StaticResource ScrollThumb}"/></Track.Thumb></Track>
        </ControlTemplate></Setter.Value></Setter>
        <Style.Triggers><Trigger Property="Orientation" Value="Horizontal">
          <Setter Property="Width" Value="Auto"/><Setter Property="MinWidth" Value="0"/><Setter Property="Height" Value="12"/><Setter Property="MinHeight" Value="12"/>
          <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ScrollBar">
            <Track x:Name="PART_Track" Orientation="Horizontal" IsDirectionReversed="False"><Track.Thumb><Thumb Style="{StaticResource ScrollThumb}"/></Track.Thumb></Track>
          </ControlTemplate></Setter.Value></Setter>
        </Trigger></Style.Triggers>
      </Style>
      <Style TargetType="ScrollViewer">
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ScrollViewer">
          <Grid>
            <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
            <Grid.RowDefinitions><RowDefinition Height="*"/><RowDefinition Height="Auto"/></Grid.RowDefinitions>
            <ScrollContentPresenter x:Name="PART_ScrollContentPresenter" Margin="{TemplateBinding Padding}" CanContentScroll="{TemplateBinding CanContentScroll}"/>
            <ScrollBar x:Name="PART_VerticalScrollBar" Grid.Column="1" Value="{TemplateBinding VerticalOffset}" Maximum="{TemplateBinding ScrollableHeight}" ViewportSize="{TemplateBinding ViewportHeight}" Visibility="{TemplateBinding ComputedVerticalScrollBarVisibility}"/>
            <ScrollBar x:Name="PART_HorizontalScrollBar" Grid.Row="1" Orientation="Horizontal" Value="{TemplateBinding HorizontalOffset}" Maximum="{TemplateBinding ScrollableWidth}" ViewportSize="{TemplateBinding ViewportWidth}" Visibility="{TemplateBinding ComputedHorizontalScrollBarVisibility}"/>
          </Grid>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <!-- Buttons -->
      <Style x:Key="Btn" TargetType="Button">
        <Setter Property="Background" Value="#1E2432"/><Setter Property="BorderBrush" Value="#2E3648"/><Setter Property="BorderThickness" Value="1"/>
        <Setter Property="Foreground" Value="#E9ECF2"/><Setter Property="Padding" Value="14,7"/><Setter Property="Cursor" Value="Hand"/>
        <Setter Property="FocusVisualStyle" Value="{x:Null}"/><Setter Property="HorizontalContentAlignment" Value="Center"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Button">
          <Border x:Name="Ring" CornerRadius="11" BorderThickness="2" BorderBrush="Transparent">
            <Border x:Name="Bd" CornerRadius="9" Background="{TemplateBinding Background}" BorderBrush="{TemplateBinding BorderBrush}" BorderThickness="{TemplateBinding BorderThickness}" Padding="{TemplateBinding Padding}">
              <ContentPresenter HorizontalAlignment="{TemplateBinding HorizontalContentAlignment}" VerticalAlignment="Center" RecognizesAccessKey="True"/>
            </Border>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Ring" Property="BorderBrush" Value="#FBBF24"/></Trigger>
            <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.45"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
        <Style.Triggers>
          <Trigger Property="IsMouseOver" Value="True"><Setter Property="Background" Value="#272F42"/><Setter Property="BorderBrush" Value="#46516B"/></Trigger>
          <Trigger Property="IsPressed" Value="True"><Setter Property="Background" Value="#181D29"/></Trigger>
        </Style.Triggers>
      </Style>
      <Style TargetType="Button" BasedOn="{StaticResource Btn}"/>
      <Style x:Key="AccentBtn" TargetType="Button" BasedOn="{StaticResource Btn}">
        <Setter Property="Background" Value="#F59E0B"/><Setter Property="BorderBrush" Value="#F59E0B"/><Setter Property="Foreground" Value="#0B0E14"/><Setter Property="FontWeight" Value="SemiBold"/>
        <Style.Triggers>
          <Trigger Property="IsMouseOver" Value="True"><Setter Property="Background" Value="#FBBF24"/><Setter Property="BorderBrush" Value="#FBBF24"/></Trigger>
          <Trigger Property="IsPressed" Value="True"><Setter Property="Background" Value="#D97706"/><Setter Property="BorderBrush" Value="#D97706"/></Trigger>
        </Style.Triggers>
      </Style>
      <Style x:Key="DangerBtn" TargetType="Button" BasedOn="{StaticResource Btn}">
        <Setter Property="Background" Value="Transparent"/><Setter Property="BorderBrush" Value="#7A3A44"/><Setter Property="Foreground" Value="#FF9A9A"/>
        <Style.Triggers><Trigger Property="IsMouseOver" Value="True"><Setter Property="Background" Value="#2C1A20"/><Setter Property="BorderBrush" Value="#A04A58"/></Trigger></Style.Triggers>
      </Style>
      <Style x:Key="GhostBtn" TargetType="Button" BasedOn="{StaticResource Btn}">
        <Setter Property="Background" Value="Transparent"/><Setter Property="BorderBrush" Value="Transparent"/><Setter Property="Foreground" Value="#FBBF24"/>
        <Style.Triggers><Trigger Property="IsMouseOver" Value="True"><Setter Property="Background" Value="#261F12"/><Setter Property="BorderBrush" Value="#261F12"/></Trigger></Style.Triggers>
      </Style>
      <Style x:Key="TileBtn" TargetType="Button" BasedOn="{StaticResource Btn}">
        <Setter Property="Background" Value="#121722"/><Setter Property="BorderBrush" Value="#1F2738"/><Setter Property="Padding" Value="18,15"/>
        <Setter Property="HorizontalContentAlignment" Value="Stretch"/><Setter Property="Width" Value="260"/><Setter Property="Margin" Value="0,0,14,14"/>
        <Style.Triggers><Trigger Property="IsMouseOver" Value="True"><Setter Property="Background" Value="#181F2E"/><Setter Property="BorderBrush" Value="#D97706"/></Trigger></Style.Triggers>
      </Style>
      <Style x:Key="GlanceCard" TargetType="Button">
        <Setter Property="Background" Value="#121722"/><Setter Property="BorderBrush" Value="#1F2738"/><Setter Property="BorderThickness" Value="1"/>
        <Setter Property="Foreground" Value="#EEF2F8"/><Setter Property="Padding" Value="16,13"/><Setter Property="Margin" Value="0,0,12,0"/>
        <Setter Property="Cursor" Value="Hand"/><Setter Property="FocusVisualStyle" Value="{x:Null}"/>
        <Setter Property="HorizontalContentAlignment" Value="Stretch"/><Setter Property="VerticalContentAlignment" Value="Center"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Button">
          <Border x:Name="Ring" CornerRadius="16" BorderThickness="2" BorderBrush="Transparent">
            <Border x:Name="Bd" CornerRadius="14" Background="{TemplateBinding Background}" BorderBrush="{TemplateBinding BorderBrush}" BorderThickness="{TemplateBinding BorderThickness}" Padding="{TemplateBinding Padding}">
              <ContentPresenter HorizontalAlignment="{TemplateBinding HorizontalContentAlignment}" VerticalAlignment="{TemplateBinding VerticalContentAlignment}"/>
            </Border>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="Background" Value="#171E2D"/><Setter TargetName="Bd" Property="BorderBrush" Value="#354360"/></Trigger>
            <Trigger Property="IsPressed" Value="True"><Setter TargetName="Bd" Property="Background" Value="#101520"/></Trigger>
            <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Ring" Property="BorderBrush" Value="#FBBF24"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="ChipBtn" TargetType="Button" BasedOn="{StaticResource Btn}">
        <Setter Property="Background" Value="#121722"/><Setter Property="BorderBrush" Value="#252F44"/><Setter Property="Padding" Value="12,6"/>
        <Setter Property="FontSize" Value="12.5"/><Setter Property="Foreground" Value="#CBD5E6"/>
        <Style.Triggers><Trigger Property="IsMouseOver" Value="True"><Setter Property="Background" Value="#181F2E"/><Setter Property="BorderBrush" Value="#465575"/><Setter Property="Foreground" Value="#FFFFFF"/></Trigger></Style.Triggers>
      </Style>
      <Style x:Key="ChromeBtn" TargetType="Button">
        <Setter Property="Width" Value="46"/><Setter Property="Height" Value="54"/><Setter Property="Foreground" Value="#9BA6BA"/><Setter Property="Background" Value="Transparent"/>
        <Setter Property="FontFamily" Value="Segoe MDL2 Assets"/><Setter Property="FontSize" Value="10"/><Setter Property="Focusable" Value="False"/>
        <Setter Property="WindowChrome.IsHitTestVisibleInChrome" Value="True"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Button">
          <Border Background="{TemplateBinding Background}"><ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/></Border>
        </ControlTemplate></Setter.Value></Setter>
        <Style.Triggers><Trigger Property="IsMouseOver" Value="True"><Setter Property="Background" Value="#1A2130"/><Setter Property="Foreground" Value="#FFFFFF"/></Trigger></Style.Triggers>
      </Style>
      <Style x:Key="ChromeCloseBtn" TargetType="Button" BasedOn="{StaticResource ChromeBtn}">
        <Style.Triggers><Trigger Property="IsMouseOver" Value="True"><Setter Property="Background" Value="#C42B1C"/><Setter Property="Foreground" Value="#FFFFFF"/></Trigger></Style.Triggers>
      </Style>
      <Style x:Key="NavLink" TargetType="Button">
        <Setter Property="Foreground" Value="#8E9AB0"/><Setter Property="FontSize" Value="13.5"/><Setter Property="Cursor" Value="Hand"/><Setter Property="FocusVisualStyle" Value="{x:Null}"/><Setter Property="Margin" Value="0,1"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Button">
          <Border x:Name="Bd" CornerRadius="10" Background="Transparent" Padding="12,8" BorderThickness="1.5" BorderBrush="Transparent">
            <Grid><Grid.ColumnDefinitions><ColumnDefinition Width="26"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
              <TextBlock Text="{Binding Tag, RelativeSource={RelativeSource TemplatedParent}}" FontFamily="Segoe MDL2 Assets" FontSize="14" VerticalAlignment="Center"/>
              <ContentPresenter Grid.Column="1" VerticalAlignment="Center" RecognizesAccessKey="True"/></Grid>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="Background" Value="#151B28"/><Setter Property="Foreground" Value="#EEF2F8"/></Trigger>
            <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Bd" Property="BorderBrush" Value="#FBBF24"/></Trigger>
            <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.45"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="Nav" TargetType="RadioButton">
        <Setter Property="Foreground" Value="#A8B3C7"/><Setter Property="FontSize" Value="14.5"/><Setter Property="FontWeight" Value="Medium"/><Setter Property="Margin" Value="0,2"/>
        <Setter Property="Cursor" Value="Hand"/><Setter Property="FocusVisualStyle" Value="{x:Null}"/><Setter Property="GroupName" Value="Nav"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="RadioButton">
          <Border x:Name="Bd" CornerRadius="11" Background="Transparent" Padding="12,10" BorderThickness="1.5" BorderBrush="Transparent">
            <Grid><Grid.ColumnDefinitions><ColumnDefinition Width="28"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
              <Border x:Name="Bar" Width="3" CornerRadius="2" Background="#F59E0B" HorizontalAlignment="Left" Margin="-13,2,0,2" Visibility="Hidden"/>
              <TextBlock x:Name="Ico" Text="{Binding Tag, RelativeSource={RelativeSource TemplatedParent}}" FontFamily="Segoe MDL2 Assets" FontSize="15.5" VerticalAlignment="Center"/>
              <ContentPresenter Grid.Column="1" VerticalAlignment="Center" RecognizesAccessKey="True"/></Grid>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="Background" Value="#151B28"/><Setter Property="Foreground" Value="#EEF2F8"/></Trigger>
            <Trigger Property="IsChecked" Value="True"><Setter TargetName="Bd" Property="Background" Value="#1D170E"/><Setter Property="Foreground" Value="#FFFFFF"/><Setter TargetName="Ico" Property="Foreground" Value="#FBBF24"/><Setter TargetName="Bar" Property="Visibility" Value="Visible"/></Trigger>
            <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Bd" Property="BorderBrush" Value="#FBBF24"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="ModeCard" TargetType="RadioButton">
        <Setter Property="GroupName" Value="Mode"/><Setter Property="Margin" Value="0,0,14,11"/><Setter Property="Cursor" Value="Hand"/>
        <Setter Property="Foreground" Value="#EEF2F8"/><Setter Property="FocusVisualStyle" Value="{x:Null}"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="RadioButton">
          <Border x:Name="Ring" CornerRadius="17" BorderThickness="2" BorderBrush="Transparent">
            <Border x:Name="Bd" CornerRadius="15" Background="#121722" BorderBrush="#1F2738" BorderThickness="1.5" Padding="17,13">
              <ContentPresenter/>
            </Border>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="Background" Value="#171E2D"/><Setter TargetName="Bd" Property="BorderBrush" Value="#374561"/></Trigger>
            <Trigger Property="IsChecked" Value="True"><Setter TargetName="Bd" Property="Background" Value="#1C170E"/><Setter TargetName="Bd" Property="BorderBrush" Value="#F59E0B"/></Trigger>
            <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Ring" Property="BorderBrush" Value="#FBBF24"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="ScaleChoice" TargetType="RadioButton">
        <Setter Property="GroupName" Value="RenderScale"/><Setter Property="Margin" Value="0,0,6,0"/><Setter Property="Cursor" Value="Hand"/>
        <Setter Property="Foreground" Value="#EEF2F8"/><Setter Property="FocusVisualStyle" Value="{x:Null}"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="RadioButton">
          <Border x:Name="Ring" CornerRadius="11" BorderThickness="1.5" BorderBrush="Transparent">
            <Border x:Name="Bd" CornerRadius="9" Background="#0C1018" BorderBrush="#1F2738" BorderThickness="1" Padding="12,6">
              <ContentPresenter VerticalAlignment="Center"/>
            </Border>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="Background" Value="#171E2D"/><Setter TargetName="Bd" Property="BorderBrush" Value="#374561"/></Trigger>
            <Trigger Property="IsChecked" Value="True"><Setter TargetName="Bd" Property="Background" Value="#241C0F"/><Setter TargetName="Bd" Property="BorderBrush" Value="#F59E0B"/></Trigger>
            <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Ring" Property="BorderBrush" Value="#FBBF24"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="PlayBtn" TargetType="Button">
        <Setter Property="Foreground" Value="#090C12"/><Setter Property="Cursor" Value="Hand"/><Setter Property="MinWidth" Value="224"/><Setter Property="Height" Value="62"/>
        <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Button">
          <Border x:Name="Ring" CornerRadius="17" BorderThickness="2" BorderBrush="Transparent" Padding="2">
            <Border x:Name="Bd" CornerRadius="14" Padding="32,0">
              <Border.Background><LinearGradientBrush StartPoint="0,0" EndPoint="1,1"><GradientStop Color="#FBBF24" Offset="0"/><GradientStop Color="#F59E0B" Offset="0.55"/><GradientStop Color="#D97706" Offset="1"/></LinearGradientBrush></Border.Background>
              <Border.Effect><DropShadowEffect Color="#F59E0B" BlurRadius="22" ShadowDepth="0" Opacity="0.42"/></Border.Effect>
              <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
            </Border>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="Background" Value="#FCD34D"/>
              <Setter TargetName="Bd" Property="Effect"><Setter.Value><DropShadowEffect Color="#FBBF24" BlurRadius="30" ShadowDepth="0" Opacity="0.7"/></Setter.Value></Setter></Trigger>
            <Trigger Property="IsPressed" Value="True"><Setter TargetName="Bd" Property="Background" Value="#D97706"/></Trigger>
            <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Ring" Property="BorderBrush" Value="#FDE68A"/></Trigger>
            <Trigger Property="IsEnabled" Value="False"><Setter TargetName="Bd" Property="Background" Value="#212838"/><Setter TargetName="Bd" Property="Effect" Value="{x:Null}"/><Setter Property="Foreground" Value="#738098"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <!-- Inputs and lists -->
      <Style TargetType="TextBox">
        <Setter Property="Background" Value="#0E121A"/><Setter Property="Foreground" Value="#E9ECF2"/><Setter Property="BorderBrush" Value="#273042"/><Setter Property="BorderThickness" Value="1"/>
        <Setter Property="CaretBrush" Value="#FBBF24"/><Setter Property="SelectionBrush" Value="#D97706"/><Setter Property="Padding" Value="8,6"/><Setter Property="FocusVisualStyle" Value="{x:Null}"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="TextBox">
          <Border x:Name="Bd" CornerRadius="8" Background="{TemplateBinding Background}" BorderBrush="{TemplateBinding BorderBrush}" BorderThickness="{TemplateBinding BorderThickness}">
            <ScrollViewer x:Name="PART_ContentHost" Padding="{TemplateBinding Padding}" Focusable="False"/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="BorderBrush" Value="#3C465E"/></Trigger>
            <Trigger Property="IsKeyboardFocusWithin" Value="True"><Setter TargetName="Bd" Property="BorderBrush" Value="#F59E0B"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style TargetType="ListBoxItem">
        <Setter Property="Foreground" Value="#E9ECF2"/><Setter Property="FocusVisualStyle" Value="{x:Null}"/><Setter Property="HorizontalContentAlignment" Value="Stretch"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ListBoxItem">
          <Border x:Name="Bd" CornerRadius="8" Padding="10,7" Margin="0,1,4,1" Background="Transparent" BorderThickness="1.5" BorderBrush="Transparent"><ContentPresenter/></Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="Background" Value="#191F2C"/></Trigger>
            <Trigger Property="IsSelected" Value="True"><Setter TargetName="Bd" Property="Background" Value="#261F12"/></Trigger>
            <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Bd" Property="BorderBrush" Value="#F59E0B"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style TargetType="ToolTip"><Setter Property="Background" Value="#191F2C"/><Setter Property="Foreground" Value="#E9ECF2"/><Setter Property="BorderBrush" Value="#364056"/><Setter Property="Padding" Value="8,5"/></Style>
      <Style x:Key="WarnCheckBox" TargetType="CheckBox">
        <Setter Property="Foreground" Value="#DEC89E"/>
        <Setter Property="FontSize" Value="12.5"/>
        <Setter Property="Cursor" Value="Hand"/>
        <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
        <Setter Property="VerticalContentAlignment" Value="Center"/>
        <Setter Property="Template">
          <Setter.Value>
            <ControlTemplate TargetType="CheckBox">
              <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                <Border x:Name="Ring" CornerRadius="6" BorderThickness="1.5" BorderBrush="Transparent" Padding="1" Margin="0,0,7,0" VerticalAlignment="Center">
                  <Border x:Name="Box" Width="16" Height="16" CornerRadius="4" Background="#16130D" BorderBrush="#8A6A32" BorderThickness="1.5">
                    <Path x:Name="CheckMark" Data="M3,8 L6.5,11.5 L13,4.5" Stroke="#0B0E14" StrokeThickness="2.2" StrokeStartLineCap="Round" StrokeEndLineCap="Round" StrokeLineJoin="Round" Visibility="Collapsed"/>
                  </Border>
                </Border>
                <ContentPresenter VerticalAlignment="Center" RecognizesAccessKey="True"/>
              </StackPanel>
              <ControlTemplate.Triggers>
                <Trigger Property="IsMouseOver" Value="True">
                  <Setter TargetName="Box" Property="BorderBrush" Value="#FBBF24"/>
                  <Setter Property="Foreground" Value="#F8E7C2"/>
                </Trigger>
                <Trigger Property="IsChecked" Value="True">
                  <Setter TargetName="Box" Property="Background" Value="#F59E0B"/>
                  <Setter TargetName="Box" Property="BorderBrush" Value="#F59E0B"/>
                  <Setter TargetName="CheckMark" Property="Visibility" Value="Visible"/>
                </Trigger>
                <Trigger Property="IsKeyboardFocused" Value="True">
                  <Setter TargetName="Ring" Property="BorderBrush" Value="#FBBF24"/>
                </Trigger>
                <Trigger Property="IsEnabled" Value="False">
                  <Setter Property="Opacity" Value="0.45"/>
                </Trigger>
              </ControlTemplate.Triggers>
            </ControlTemplate>
          </Setter.Value>
        </Setter>
      </Style>
      <!-- Mirrored F1 settings controls -->
      <Style x:Key="SubTab" TargetType="RadioButton">
        <Setter Property="GroupName" Value="F1Page"/><Setter Property="Foreground" Value="#B9C0CE"/><Setter Property="FontSize" Value="13.5"/><Setter Property="FontWeight" Value="SemiBold"/>
        <Setter Property="Margin" Value="0,0,8,0"/><Setter Property="Cursor" Value="Hand"/><Setter Property="FocusVisualStyle" Value="{x:Null}"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="RadioButton">
          <Border x:Name="Bd" CornerRadius="9" Background="#131720" BorderBrush="#222938" BorderThickness="1" Padding="14,7">
            <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="Background" Value="#1A202E"/><Setter TargetName="Bd" Property="BorderBrush" Value="#3C465E"/></Trigger>
            <Trigger Property="IsChecked" Value="True"><Setter TargetName="Bd" Property="Background" Value="#261F12"/><Setter TargetName="Bd" Property="BorderBrush" Value="#F59E0B"/><Setter Property="Foreground" Value="#FCD34D"/></Trigger>
            <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Bd" Property="BorderBrush" Value="#FBBF24"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="F1Toggle" TargetType="ToggleButton">
        <Setter Property="MinWidth" Value="120"/><Setter Property="Height" Value="32"/><Setter Property="HorizontalAlignment" Value="Right"/>
        <Setter Property="Cursor" Value="Hand"/><Setter Property="FocusVisualStyle" Value="{x:Null}"/>
        <Setter Property="Foreground" Value="#B9C0CE"/><Setter Property="FontWeight" Value="SemiBold"/><Setter Property="FontSize" Value="13"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ToggleButton">
          <Border x:Name="Bd" CornerRadius="16" Background="#1D2230" BorderBrush="#2E3648" BorderThickness="1" Padding="12,0">
            <Grid>
              <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
              <Ellipse x:Name="Knob" Width="12" Height="12" Fill="#6B7385" VerticalAlignment="Center" Margin="0,0,8,0"/>
              <ContentPresenter Grid.Column="1" HorizontalAlignment="Center" VerticalAlignment="Center"/>
            </Grid>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="BorderBrush" Value="#46516B"/></Trigger>
            <Trigger Property="IsChecked" Value="True">
              <Setter TargetName="Bd" Property="Background" Value="#123326"/><Setter TargetName="Bd" Property="BorderBrush" Value="#3FCF8E"/>
              <Setter TargetName="Knob" Property="Fill" Value="#3FCF8E"/><Setter Property="Foreground" Value="#6EE7B7"/>
            </Trigger>
            <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Bd" Property="BorderBrush" Value="#FBBF24"/></Trigger>
            <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.45"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="F1ComboItem" TargetType="ComboBoxItem">
        <Setter Property="Foreground" Value="#E9ECF2"/><Setter Property="Background" Value="Transparent"/><Setter Property="Padding" Value="10,6"/><Setter Property="Cursor" Value="Hand"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ComboBoxItem">
          <Border x:Name="Bd" Background="{TemplateBinding Background}" Padding="{TemplateBinding Padding}" CornerRadius="6" Margin="0,1">
            <ContentPresenter VerticalAlignment="Center"/>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsSelected" Value="True"><Setter TargetName="Bd" Property="Background" Value="#1E2536"/><Setter Property="Foreground" Value="#FFFFFF"/></Trigger>
            <Trigger Property="IsHighlighted" Value="True"><Setter TargetName="Bd" Property="Background" Value="#261F12"/><Setter Property="Foreground" Value="#FCD34D"/></Trigger>
            <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.45"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="F1Combo" TargetType="ComboBox">
        <Setter Property="Width" Value="248"/><Setter Property="Height" Value="34"/><Setter Property="HorizontalAlignment" Value="Right"/>
        <Setter Property="Foreground" Value="#E9ECF2"/><Setter Property="Background" Value="#0E121A"/>
        <Setter Property="BorderBrush" Value="#273042"/><Setter Property="BorderThickness" Value="1"/><Setter Property="Padding" Value="10,4"/><Setter Property="Cursor" Value="Hand"/>
        <Setter Property="ItemContainerStyle" Value="{StaticResource F1ComboItem}"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ComboBox">
          <Grid>
            <ToggleButton x:Name="ToggleBtn" Focusable="False" IsChecked="{Binding IsDropDownOpen, Mode=TwoWay, RelativeSource={RelativeSource TemplatedParent}}" ClickMode="Press" Background="Transparent" BorderThickness="0">
              <ToggleButton.Template><ControlTemplate TargetType="ToggleButton">
                <Border x:Name="Bd" CornerRadius="8" Background="#0E121A" BorderBrush="#273042" BorderThickness="1">
                  <Grid>
                    <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="28"/></Grid.ColumnDefinitions>
                    <Path Grid.Column="1" Data="M0,0 L5,5 L10,0" Stroke="#98A2B3" StrokeThickness="1.5" HorizontalAlignment="Center" VerticalAlignment="Center"/>
                  </Grid>
                </Border>
                <ControlTemplate.Triggers>
                  <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="BorderBrush" Value="#46516B"/></Trigger>
                  <Trigger Property="IsChecked" Value="True"><Setter TargetName="Bd" Property="BorderBrush" Value="#F59E0B"/></Trigger>
                </ControlTemplate.Triggers>
              </ControlTemplate></ToggleButton.Template>
            </ToggleButton>
            <ContentPresenter x:Name="ContentSite" IsHitTestVisible="False" Content="{TemplateBinding SelectionBoxItem}" ContentTemplate="{TemplateBinding SelectionBoxItemTemplate}" ContentStringFormat="{TemplateBinding SelectionBoxItemStringFormat}" Margin="10,4,30,4" VerticalAlignment="Center" HorizontalAlignment="Left"/>
            <Popup x:Name="Popup" Placement="Bottom" IsOpen="{TemplateBinding IsDropDownOpen}" AllowsTransparency="True" Focusable="False" PopupAnimation="Slide">
              <Border x:Name="DropDownBorder" MinWidth="{TemplateBinding ActualWidth}" MaxHeight="320" Background="#131720" BorderBrush="#364056" BorderThickness="1" CornerRadius="8" Padding="4" Margin="0,2,0,0">
                <ScrollViewer SnapsToDevicePixels="True"><StackPanel IsItemsHost="True" KeyboardNavigation.DirectionalNavigation="Contained"/></ScrollViewer>
              </Border>
            </Popup>
          </Grid>
          <ControlTemplate.Triggers>
            <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.45"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="F1Expander" TargetType="Expander">
        <Setter Property="Foreground" Value="#B9C0CE"/><Setter Property="Margin" Value="0,16,0,0"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Expander">
          <StackPanel>
            <ToggleButton x:Name="HeaderBtn" IsChecked="{Binding IsExpanded, Mode=TwoWay, RelativeSource={RelativeSource TemplatedParent}}" Cursor="Hand" FocusVisualStyle="{x:Null}" HorizontalContentAlignment="Stretch">
              <ToggleButton.Template><ControlTemplate TargetType="ToggleButton">
                <Border x:Name="HdrBd" CornerRadius="10" Background="#131720" BorderBrush="#222938" BorderThickness="1" Padding="14,10">
                  <Grid>
                    <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
                    <Path x:Name="Arrow" Data="M0,0 L5,5 L0,10" Stroke="#98A2B3" StrokeThickness="1.75" VerticalAlignment="Center" Margin="0,0,10,0"/>
                    <ContentPresenter Grid.Column="1" Content="{Binding Header, RelativeSource={RelativeSource AncestorType=Expander}}" VerticalAlignment="Center" TextElement.Foreground="#D5DCE8" TextElement.FontWeight="SemiBold"/>
                  </Grid>
                </Border>
                <ControlTemplate.Triggers>
                  <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="HdrBd" Property="Background" Value="#1A202E"/><Setter TargetName="HdrBd" Property="BorderBrush" Value="#3C465E"/></Trigger>
                  <Trigger Property="IsChecked" Value="True"><Setter TargetName="Arrow" Property="Data" Value="M0,2 L5,7 L10,2"/><Setter TargetName="Arrow" Property="Stroke" Value="#F59E0B"/><Setter TargetName="HdrBd" Property="BorderBrush" Value="#4A3716"/></Trigger>
                </ControlTemplate.Triggers>
              </ControlTemplate></ToggleButton.Template>
            </ToggleButton>
            <ContentPresenter x:Name="ExpandSite" Visibility="Collapsed"/>
          </StackPanel>
          <ControlTemplate.Triggers>
            <Trigger Property="IsExpanded" Value="True"><Setter TargetName="ExpandSite" Property="Visibility" Value="Visible"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="PrebuildOption" TargetType="RadioButton">
        <Setter Property="Foreground" Value="#E9ECF2"/><Setter Property="Cursor" Value="Hand"/>
        <Setter Property="HorizontalContentAlignment" Value="Stretch"/><Setter Property="Margin" Value="0,0,0,10"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="RadioButton">
          <Border x:Name="Bd" CornerRadius="12" Background="#0E121A" BorderBrush="#242C3D" BorderThickness="1.5" Padding="14,12">
            <Grid>
              <Grid.ColumnDefinitions><ColumnDefinition Width="26"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
              <Grid Width="18" Height="18" VerticalAlignment="Top" Margin="0,2,0,0">
                <Ellipse x:Name="Outer" Width="18" Height="18" Stroke="#4B566E" StrokeThickness="1.8" Fill="#0B0E14"/>
                <Ellipse x:Name="Inner" Width="8" Height="8" Fill="#F59E0B" Visibility="Collapsed"/>
              </Grid>
              <ContentPresenter Grid.Column="1" VerticalAlignment="Center"/>
            </Grid>
          </Border>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Bd" Property="Background" Value="#151A25"/><Setter TargetName="Bd" Property="BorderBrush" Value="#3E4962"/></Trigger>
            <Trigger Property="IsChecked" Value="True">
              <Setter TargetName="Bd" Property="Background" Value="#1E180D"/><Setter TargetName="Bd" Property="BorderBrush" Value="#F59E0B"/>
              <Setter TargetName="Outer" Property="Stroke" Value="#F59E0B"/><Setter TargetName="Inner" Property="Visibility" Value="Visible"/>
            </Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="DarkCheck" TargetType="CheckBox">
        <Setter Property="Foreground" Value="#CBD2E0"/><Setter Property="FontSize" Value="13"/><Setter Property="Cursor" Value="Hand"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="CheckBox">
          <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
            <Border x:Name="Box" Width="18" Height="18" CornerRadius="4" Background="#0E121A" BorderBrush="#46516B" BorderThickness="1.5" Margin="0,0,10,0" VerticalAlignment="Center">
              <Path x:Name="Check" Data="M3,8 L7,12 L13,4" Stroke="#0B0E14" StrokeThickness="2.2" Visibility="Collapsed" HorizontalAlignment="Center" VerticalAlignment="Center"/>
            </Border>
            <ContentPresenter VerticalAlignment="Center"/>
          </StackPanel>
          <ControlTemplate.Triggers>
            <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Box" Property="BorderBrush" Value="#F59E0B"/></Trigger>
            <Trigger Property="IsChecked" Value="True">
              <Setter TargetName="Box" Property="Background" Value="#F59E0B"/><Setter TargetName="Box" Property="BorderBrush" Value="#F59E0B"/>
              <Setter TargetName="Check" Property="Visibility" Value="Visible"/>
            </Trigger>
            <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.45"/></Trigger>
          </ControlTemplate.Triggers>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
      <Style x:Key="PrebuildBar" TargetType="ProgressBar">
        <Setter Property="Height" Value="14"/><Setter Property="Background" Value="#0E121A"/><Setter Property="Foreground" Value="#F59E0B"/>
        <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ProgressBar">
          <Grid x:Name="TemplateRoot" SnapsToDevicePixels="True">
            <Border x:Name="PART_Track" CornerRadius="7" Background="{TemplateBinding Background}" BorderBrush="#273042" BorderThickness="1"/>
            <Border x:Name="PART_Indicator" CornerRadius="7" Background="{TemplateBinding Foreground}" HorizontalAlignment="Left" Margin="1"/>
          </Grid>
        </ControlTemplate></Setter.Value></Setter>
      </Style>
    </Border.Resources>

    <Grid>
      <Grid.RowDefinitions><RowDefinition Height="54"/><RowDefinition Height="*"/><RowDefinition Height="Auto"/></Grid.RowDefinitions>

      <!-- Title bar -->
      <Grid Grid.Row="0" Background="#0D1119">
        <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
        <Border Grid.ColumnSpan="3" Height="2" VerticalAlignment="Top" Background="#F59E0B"/>
        <Border Grid.ColumnSpan="3" Height="1" VerticalAlignment="Bottom" Background="#1A2232"/>
        <StackPanel Orientation="Horizontal" Margin="18,0,0,0" VerticalAlignment="Center">
          <Grid Width="28" Height="28" VerticalAlignment="Center">
            <Image x:Name="HeaderAppIcon" Width="28" Height="28" Stretch="Uniform" RenderOptions.BitmapScalingMode="HighQuality" Visibility="Collapsed"/>
            <Viewbox x:Name="HeaderFallbackIcon" Width="24" Height="24">
              <Canvas Width="24" Height="24">
                <Path Data="M2,3 L8.2,3 L12,9.2 L15.8,3 L22,3 L15.2,12 L22,21 L15.8,21 L12,14.8 L8.2,21 L2,21 L8.8,12 Z" Fill="#F59E0B"/>
                <Path Data="M10.2,3 L13.8,3 L12,6.4 Z" Fill="#FDE68A"/>
                <Path Data="M10.2,21 L13.8,21 L12,17.6 Z" Fill="#D97706"/>
              </Canvas>
            </Viewbox>
          </Grid>
          <TextBlock x:Name="HeaderBrandText" Text="@@XIAOHU_BRAND@@" FontWeight="Bold" FontSize="16" Foreground="#F8FAFC" Margin="11,0,0,0" VerticalAlignment="Center"/>
          <TextBlock Text=" Launcher" FontWeight="Medium" FontSize="15.5" Foreground="#8A96AD" VerticalAlignment="Center"/>
          <Border Background="#151B28" BorderBrush="#252F44" BorderThickness="1" CornerRadius="8" Padding="9,2.5" Margin="12,0,0,0" VerticalAlignment="Center">
            <TextBlock x:Name="VersionText" Text="reading version..." FontSize="11.5" Foreground="#C8D2E3"/>
          </Border>
        </StackPanel>
        <StackPanel Grid.Column="2" Orientation="Horizontal">
          <Button x:Name="MinBtn" Style="{StaticResource ChromeBtn}" Content="&#xE921;" ToolTip="Minimize"/>
          <Button x:Name="MaxBtn" Style="{StaticResource ChromeBtn}" Content="&#xE922;" ToolTip="Maximize"/>
          <Button x:Name="CloseBtn" Style="{StaticResource ChromeCloseBtn}" Content="&#xE8BB;" ToolTip="Close"/>
        </StackPanel>
      </Grid>

      <!-- Body: navigation and pages -->
      <Grid Grid.Row="1">
        <Grid.ColumnDefinitions><ColumnDefinition Width="220"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
        <Border Grid.Column="0" Background="#0D1119" BorderBrush="#1A2232" BorderThickness="0,0,1,0">
          <DockPanel LastChildFill="False">
            <StackPanel DockPanel.Dock="Top" Margin="12,14,12,0">
              <RadioButton x:Name="NavPlay" Style="{StaticResource Nav}" Tag="&#xE768;" Content="_Play" IsChecked="True" ToolTip="Ctrl+1"/>
              <RadioButton x:Name="NavSystem" Style="{StaticResource Nav}" Tag="&#xE7F4;" ToolTip="Ctrl+2 (Hardware, SDKs, shader cache, game folder)">
                <Grid>
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <AccessText Text="This _PC" VerticalAlignment="Center"/>
                  <Ellipse x:Name="NavSystemDot" Grid.Column="1" Width="8" Height="8" Fill="#F59E0B" VerticalAlignment="Center" Margin="6,0,2,0" Visibility="Collapsed"/>
                </Grid>
              </RadioButton>
              <RadioButton x:Name="NavSaves" Style="{StaticResource Nav}" Tag="&#xE74E;" Content="Sa_ves" ToolTip="Ctrl+3"/>
              <RadioButton x:Name="NavMods" Style="{StaticResource Nav}" Tag="&#xE7B8;" Content="_Mods" ToolTip="Ctrl+4"/>
              <RadioButton x:Name="NavController" Style="{StaticResource Nav}" Tag="&#xE7FC;" Content="C_ontroller" ToolTip="Ctrl+8"/>
              <RadioButton x:Name="NavSettings" Style="{StaticResource Nav}" Tag="&#xE713;" Content="_Settings" ToolTip="Ctrl+5"/>
              <RadioButton x:Name="NavReport" Style="{StaticResource Nav}" Tag="&#xE8A5;" Content="_Report" ToolTip="Ctrl+6"/>
              <RadioButton x:Name="NavHelp" Style="{StaticResource Nav}" Tag="&#xE897;" Content="_Help" ToolTip="Ctrl+7"/>
            </StackPanel>
            <StackPanel DockPanel.Dock="Bottom" Margin="12,0,12,14">
              <Border Height="1" Background="#1A2232" Margin="8,0,8,10"/>
              <Button x:Name="UpdateCheckBtn" Style="{StaticResource NavLink}" Tag="&#xE72C;" Content="Check for updates"
                      AutomationProperties.Name="Check for updates"
                      ToolTip="Check GitHub Releases for a newer Xiaohu version"/>
              <TextBlock x:Name="UpdateHintText" Foreground="#6F7B91" FontSize="11.5" Margin="38,0,8,8" TextWrapping="Wrap" Visibility="Collapsed"/>
              <TextBlock Text="QUICK LINKS" Style="{StaticResource Caps}" Margin="12,6,0,6"/>
              <Button x:Name="LinkLogs" Style="{StaticResource NavLink}" Tag="&#xE838;" Content="Logs folder"/>
              <Button x:Name="LinkCache" Style="{StaticResource NavLink}" Tag="&#xE8B7;" Content="Shader cache"/>
              <Button x:Name="LinkGuide" Style="{StaticResource NavLink}" Tag="&#xE7C3;" Content="How to run"/>
              <Button x:Name="LinkKbm" Style="{StaticResource NavLink}" Tag="&#xE765;" Content="Keyboard and mouse"/>
            </StackPanel>
          </DockPanel>
        </Border>

        <Grid x:Name="Pages" Grid.Column="1" Background="#090C12">
          <!-- PLAY -->
          <Grid x:Name="PagePlay">
           <Grid.RowDefinitions><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/><RowDefinition Height="*"/><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/></Grid.RowDefinitions>
           <!-- Automatic update banner: shown when a newer release is available, during download/verify, or on error. -->
           <Border x:Name="UpdateBanner" Grid.Row="0" Style="{StaticResource AccentCard}" Margin="28,16,28,0" Padding="18,13" Visibility="Collapsed">
             <Grid>
               <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
               <TextBlock x:Name="UpdateBannerIcon" Text="&#xE896;" FontFamily="Segoe MDL2 Assets" FontSize="18" Foreground="#FBBF24" VerticalAlignment="Top" Margin="0,2,12,0"/>
               <StackPanel Grid.Column="1" VerticalAlignment="Center" Margin="0,0,16,0">
                 <TextBlock x:Name="UpdateBannerTitle" Text="Xiaohu update available" FontSize="14.5" FontWeight="SemiBold" Foreground="#FDE68A" TextWrapping="Wrap"/>
                 <TextBlock x:Name="UpdateBannerSub" Text="" FontSize="12.5" Foreground="#D4C29E" TextWrapping="Wrap" Margin="0,2,0,0" Visibility="Collapsed"/>
                 <ProgressBar x:Name="UpdateProgressBar" Style="{StaticResource PrebuildBar}" Height="8" Minimum="0" Maximum="100" Value="0" Margin="0,8,0,0" Visibility="Collapsed"/>
               </StackPanel>
               <WrapPanel Grid.Column="2" VerticalAlignment="Center">
                 <Button x:Name="UpdateNowBtn" Style="{StaticResource AccentBtn}" Content="Update now" Padding="14,6" Margin="0,0,8,0"
                         AutomationProperties.Name="Update now"
                         ToolTip="Download, verify the Ed25519 release signature, and update Xiaohu in place while keeping your settings, saves, mods, and caches"/>
                 <Button x:Name="UpdateNotesBtn" Style="{StaticResource GhostBtn}" Content="Release notes" Padding="10,6" Margin="0,0,6,0"
                         AutomationProperties.Name="Release notes"
                         ToolTip="Open the release notes in your default browser"/>
                 <Button x:Name="UpdateLaterBtn" Content="Later" Padding="12,6"
                         AutomationProperties.Name="Later"
                         ToolTip="Hide this banner for now"/>
               </WrapPanel>
             </Grid>
           </Border>
           <!-- Last run result banner: shown when opening the launcher after a run, with one-click Report access. -->
           <Border x:Name="LastRunCard" Grid.Row="1" Style="{StaticResource Card}" Margin="28,12,28,0" Padding="15,10" Visibility="Collapsed">
             <Grid>
               <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
               <Ellipse x:Name="LastRunDot" Width="10" Height="10" Fill="#3FCF8E" VerticalAlignment="Center" Margin="0,0,10,0"/>
               <StackPanel Grid.Column="1" VerticalAlignment="Center" Margin="0,0,12,0">
                 <TextBlock x:Name="LastRunTitle" Text="" FontSize="14" FontWeight="SemiBold" Foreground="#F5F7FA" TextWrapping="Wrap"/>
                 <TextBlock x:Name="LastRunDetail" Style="{StaticResource Muted}" FontSize="12" TextWrapping="Wrap" Margin="0,1,0,0" Visibility="Collapsed"/>
               </StackPanel>
               <Button x:Name="LastRunReportBtn" Grid.Column="2" Style="{StaticResource AccentBtn}" Content="Report of the last run" Padding="12,6" VerticalAlignment="Center"
                       AutomationProperties.Name="Report of the last run"
                       ToolTip="Open the Report page and build a report of the last run"/>
             </Grid>
           </Border>
           <ScrollViewer x:Name="PlayScroll" Grid.Row="2" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="28,14,28,12" Focusable="False">
            <StackPanel x:Name="ModeColumn">
              <!-- Play header row -->
              <Grid Margin="0,0,0,12">
                <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                <StackPanel VerticalAlignment="Center" Margin="0,0,14,0">
                  <TextBlock Text="Play" Style="{StaticResource H1}"/>
                  <TextBlock Style="{StaticResource Muted}" FontSize="13" Margin="0,2,0,0" Text="Pick a mode and launch. Hardware details and rarely used options live in This PC and Settings."/>
                </StackPanel>
                <WrapPanel Grid.Column="1" VerticalAlignment="Center">
                  <Button x:Name="PlayRecPillBtn" Style="{StaticResource GhostBtn}" Content="Use recommended" Padding="11,6" Margin="0,0,8,0" Visibility="Collapsed"
                          ToolTip="Select the launcher's recommended mode for this PC"/>
                  <Button x:Name="PlayPcBadgeBtn" Style="{StaticResource ChipBtn}" Padding="12,6" ToolTip="Open This PC (hardware readiness, SDKs, game folder, shader cache)">
                    <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                      <Ellipse x:Name="PlayPcBadgeDot" Width="8" Height="8" Fill="#4A5266" VerticalAlignment="Center" Margin="0,0,8,0"/>
                      <TextBlock x:Name="PlayPcBadgeText" Text="Reading PC..." VerticalAlignment="Center"/>
                    </StackPanel>
                  </Button>
                </WrapPanel>
              </Grid>

              <!-- Status at a glance strip: Card + Driver, Shader Cache, RAM Mode, Last Run FPS -->
              <UniformGrid x:Name="StatusStripGrid" Columns="4" Margin="0,0,-12,8">
                <Button x:Name="GlanceGpuBtn" Style="{StaticResource GlanceCard}" Margin="0,0,12,10" ToolTip="Graphics card and driver version. Click to open This PC.">
                  <StackPanel>
                    <StackPanel Orientation="Horizontal" Margin="0,0,0,6">
                      <Ellipse x:Name="GlanceGpuDot" Width="8" Height="8" Fill="#4A5266" VerticalAlignment="Center" Margin="0,0,7,0"/>
                      <TextBlock Text="CARD + DRIVER" Style="{StaticResource Caps}" VerticalAlignment="Center"/>
                    </StackPanel>
                    <TextBlock x:Name="GlanceGpuVal" Text="Reading..." FontSize="15" FontWeight="SemiBold" Foreground="#F4F7FC" TextTrimming="CharacterEllipsis"/>
                    <TextBlock x:Name="GlanceGpuSub" Text="Checking GPU..." FontSize="12" Foreground="#93A0B6" Margin="0,3,0,0" TextTrimming="CharacterEllipsis"/>
                  </StackPanel>
                </Button>
                <Button x:Name="GlanceShaderBtn" Style="{StaticResource GlanceCard}" Margin="0,0,12,10" ToolTip="Shader cache readiness for current settings. Click to open This PC / Preload Shaders.">
                  <StackPanel>
                    <StackPanel Orientation="Horizontal" Margin="0,0,0,6">
                      <Ellipse x:Name="GlanceShaderDot" Width="8" Height="8" Fill="#4A5266" VerticalAlignment="Center" Margin="0,0,7,0"/>
                      <TextBlock Text="SHADER CACHE" Style="{StaticResource Caps}" VerticalAlignment="Center"/>
                    </StackPanel>
                    <TextBlock x:Name="GlanceShaderVal" Text="Checking..." FontSize="15" FontWeight="SemiBold" Foreground="#F4F7FC" TextTrimming="CharacterEllipsis"/>
                    <TextBlock x:Name="GlanceShaderSub" Text="Checking pipeline cache..." FontSize="12" Foreground="#93A0B6" Margin="0,3,0,0" TextTrimming="CharacterEllipsis"/>
                  </StackPanel>
                </Button>
                <Button x:Name="GlanceRamBtn" Style="{StaticResource GlanceCard}" Margin="0,0,12,10" ToolTip="Memory and active RAM profile. Click to open This PC.">
                  <StackPanel>
                    <StackPanel Orientation="Horizontal" Margin="0,0,0,6">
                      <Ellipse x:Name="GlanceRamDot" Width="8" Height="8" Fill="#4A5266" VerticalAlignment="Center" Margin="0,0,7,0"/>
                      <TextBlock Text="RAM MODE" Style="{StaticResource Caps}" VerticalAlignment="Center"/>
                    </StackPanel>
                    <TextBlock x:Name="GlanceRamVal" Text="Reading..." FontSize="15" FontWeight="SemiBold" Foreground="#F4F7FC" TextTrimming="CharacterEllipsis"/>
                    <TextBlock x:Name="GlanceRamSub" Text="Checking memory..." FontSize="12" Foreground="#93A0B6" Margin="0,3,0,0" TextTrimming="CharacterEllipsis"/>
                  </StackPanel>
                </Button>
                <Button x:Name="GlanceFpsBtn" Style="{StaticResource GlanceCard}" Margin="0,0,12,10" ToolTip="Median frame rate from the newest run log. Click to open Report.">
                  <StackPanel>
                    <StackPanel Orientation="Horizontal" Margin="0,0,0,6">
                      <Ellipse x:Name="GlanceFpsDot" Width="8" Height="8" Fill="#4A5266" VerticalAlignment="Center" Margin="0,0,7,0"/>
                      <TextBlock Text="LAST RUN FPS" Style="{StaticResource Caps}" VerticalAlignment="Center"/>
                    </StackPanel>
                    <TextBlock x:Name="GlanceFpsVal" Text="No runs yet" FontSize="15" FontWeight="SemiBold" Foreground="#F4F7FC" TextTrimming="CharacterEllipsis"/>
                    <TextBlock x:Name="GlanceFpsSub" Text="Click to open Report" FontSize="12" Foreground="#93A0B6" Margin="0,3,0,0" TextTrimming="CharacterEllipsis"/>
                  </StackPanel>
                </Button>
              </UniformGrid>

              <!-- Mode picker header + compact inline Render Scale selector -->
              <Grid x:Name="ModeHeaderGrid" Margin="0,0,0,10">
                <Grid.ColumnDefinitions><ColumnDefinition x:Name="ModeHdrCol0" Width="*"/><ColumnDefinition x:Name="ModeHdrCol1" Width="Auto"/></Grid.ColumnDefinitions>
                <Grid.RowDefinitions><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/></Grid.RowDefinitions>
                <StackPanel Grid.Column="0" Grid.Row="0" VerticalAlignment="Center" Margin="0,0,16,0">
                  <TextBlock Text="Choose a mode" Style="{StaticResource H2}"/>
                  <TextBlock Style="{StaticResource Muted}" FontSize="12.5" Margin="0,3,0,0" Text="RTX 50 (12 GB+) uses 4x frame gen automatically; 8 GB cards cap at 2x. Your choice is remembered."/>
                </StackPanel>
                <Border x:Name="RenderScaleBox" Grid.Column="1" Grid.Row="0" Background="#121722" BorderBrush="#1F2738" BorderThickness="1" CornerRadius="12" Padding="12,8" VerticalAlignment="Center"
                        ToolTip="High looks sharper and costs about a fifth of the frame rate with ray tracing on.">
                  <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                    <TextBlock Text="RENDER SCALE" Style="{StaticResource Caps}" VerticalAlignment="Center" Margin="2,0,10,0"/>
                    <UniformGrid x:Name="ScaleGrid" Columns="2" Margin="0,0,-6,0" KeyboardNavigation.DirectionalNavigation="Contained">
                      <RadioButton x:Name="ScaleMedium" Style="{StaticResource ScaleChoice}" Tag="medium" AutomationProperties.Name="Render scale: Medium (Recommended), 0.58">
                        <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
                          <TextBlock Text="Medium 0.58" FontSize="13" FontWeight="SemiBold" VerticalAlignment="Center"/>
                          <Border Style="{StaticResource PillAccent}" Margin="7,0,0,0" VerticalAlignment="Center"><TextBlock Text="REC" Style="{StaticResource PillText}"/></Border>
                        </StackPanel>
                      </RadioButton>
                      <RadioButton x:Name="ScaleHigh" Style="{StaticResource ScaleChoice}" Tag="high" AutomationProperties.Name="Render scale: High, 0.75">
                        <TextBlock Text="High 0.75" FontSize="13" FontWeight="SemiBold" VerticalAlignment="Center"/>
                      </RadioButton>
                    </UniformGrid>
                  </StackPanel>
                </Border>
              </Grid>

              <!-- Spacious Mode Cards -->
              <UniformGrid x:Name="ModeGrid" Columns="2" Margin="0,0,-14,0" KeyboardNavigation.DirectionalNavigation="Contained">
@@MODECARDS@@
              </UniformGrid>
            </StackPanel>
           </ScrollViewer>
           <!-- Windows 10 NVIDIA driver notice: above the PLAY bar, in the launcher's warning style (not a pop-up). -->
           <Border x:Name="DriverNoticeCard" Grid.Row="3" Style="{StaticResource WarnCard}" Margin="28,6,28,10" Padding="15,10,15,7" Visibility="Collapsed">
             <Grid>
               <Grid.ColumnDefinitions><ColumnDefinition Width="26"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
               <TextBlock Text="&#xE7BA;" FontFamily="Segoe MDL2 Assets" FontSize="17" Foreground="#F5B94A" VerticalAlignment="Top" Margin="0,2,0,0"/>
               <StackPanel Grid.Column="1">
                 <TextBlock x:Name="DriverNoticeText" TextWrapping="Wrap" FontSize="13.5" FontWeight="SemiBold" Foreground="#F5E3BE"/>
                 <WrapPanel Margin="0,7,0,0" VerticalAlignment="Center">
                   <Button x:Name="DriverDownloadBtn" Style="{StaticResource AccentBtn}" Content="Get the NVIDIA driver" Padding="12,4" Margin="0,0,10,3"
                           AutomationProperties.Name="Get the NVIDIA driver"
                           ToolTip="Open NVIDIA's official driver download page in your default browser"/>
                   <Button x:Name="DriverPlayAnywayBtn" Style="{StaticResource GhostBtn}" Content="Play anyway" Padding="10,4" Margin="0,0,14,3" FontSize="12.5"
                           AutomationProperties.Name="Play anyway"
                           ToolTip="Start the game now without updating your driver"/>
                   <CheckBox x:Name="DriverSuppressChk" Style="{StaticResource WarnCheckBox}" Content="Do not remind me for this driver version"
                             VerticalAlignment="Center" Margin="0,0,0,3"
                             AutomationProperties.Name="Do not remind me for this driver version"/>
                 </WrapPanel>
               </StackPanel>
             </Grid>
           </Border>
           <!-- The PLAY bar: always in view, below whatever scrolls. -->
           <Border Grid.Row="4" Margin="28,4,28,18" CornerRadius="16" Background="#121722" BorderBrush="#4A3716" BorderThickness="1" Padding="22,15">
             <Border.Effect><DropShadowEffect Color="#000000" BlurRadius="24" ShadowDepth="0" Opacity="0.45"/></Border.Effect>
             <Grid>
               <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/><ColumnDefinition Width="Auto"/><ColumnDefinition Width="Auto"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
               <StackPanel VerticalAlignment="Center" Margin="0,0,16,0">
                 <TextBlock x:Name="PlaySummary" Text="Mode 3" FontSize="16.5" FontWeight="SemiBold" Foreground="#F8FAFC" TextWrapping="Wrap"/>
                 <TextBlock x:Name="PlayNote" Style="{StaticResource Muted}" FontSize="12.5" Margin="0,3,0,0" Text="Opens a console window with the game's messages: keep it open while playing. In the game: F1 settings menu, F9 stats panel."/>
               </StackPanel>
               <Button x:Name="PlayPrepareBtn" Grid.Column="1" Style="{StaticResource GhostBtn}" Content="Prepare shaders" Padding="12,9" Margin="0,0,8,0" VerticalAlignment="Center"
                       AutomationProperties.Name="Prepare shaders now (optional)"
                       ToolTip="Optional: prepare common shaders ahead of time without starting the game so your first session does not stutter. Skip anytime and click PLAY."/>
               <Button x:Name="PlayReportQuickBtn" Grid.Column="2" Content="Report" Padding="14,9" Margin="0,0,12,0" VerticalAlignment="Center"
                       AutomationProperties.Name="Report"
                       ToolTip="Open the Report page to generate a diagnostic report"/>
               <Button x:Name="NeuralBtn" Grid.Column="3" Style="{StaticResource AccentBtn}" Padding="16,8" Margin="0,0,12,0" VerticalAlignment="Center"
                       AutomationProperties.Name="Play with the neural network (experimental)"
                       ToolTip="Experimental, NVIDIA cards: starts the game with the switches of PLAY-FASTER.cmd, frame generation 2x and the small neural network that forecasts when your graphics card will be done with a frame. For this start only; what you have set yourself stays.">
                 <StackPanel>
                   <TextBlock Text="Play with neural network" FontSize="14.5" FontWeight="SemiBold" HorizontalAlignment="Center"/>
                   <TextBlock Text="experimental" FontSize="11.5" Opacity="0.75" HorizontalAlignment="Center"/>
                 </StackPanel>
               </Button>
               <Button x:Name="PlayBtn" Grid.Column="4" Style="{StaticResource PlayBtn}" VerticalAlignment="Center" ToolTip="Ctrl+Enter" AutomationProperties.Name="Play">
                 <StackPanel Orientation="Horizontal">
                   <Path Data="M0,0 L15,9 L0,18 Z" Fill="{Binding Foreground, RelativeSource={RelativeSource AncestorType=Button}}" VerticalAlignment="Center" Margin="0,0,13,0"/>
                   <TextBlock Text="PLAY" FontSize="23" FontWeight="Bold" VerticalAlignment="Center"/>
                 </StackPanel>
               </Button>
             </Grid>
           </Border>
          </Grid>

          <!-- THIS PC (secondary diagnostics, SDK downloads, game folder, shader preload, Check setup) -->
          <ScrollViewer x:Name="PageSystem" Visibility="Collapsed" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="28,20,28,26" Focusable="False">
            <StackPanel>
              <Grid Margin="0,0,0,16">
                <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                <StackPanel VerticalAlignment="Center" Margin="0,0,14,0">
                  <TextBlock Text="This PC" Style="{StaticResource H1}"/>
                  <TextBlock Text="Hardware readiness, game folder, SDK downloads, and shader cache. Press F5 to read again." Style="{StaticResource Muted}" FontSize="13" Margin="0,3,0,0"/>
                </StackPanel>
                <WrapPanel Grid.Column="1" VerticalAlignment="Center">
                  <Button x:Name="CheckBtn" Content="Check setup" Padding="14,7" Margin="0,0,8,0" ToolTip="PLAY_FRAMEGEN.cmd check: paths and what is ready, without starting the game"/>
                  <Button x:Name="SysRefreshBtn" Content="Refresh (F5)" Padding="14,7" ToolTip="Re-scan hardware, game folder, SDK files, and shader cache"/>
                </WrapPanel>
              </Grid>
              <Grid x:Name="SysPageGrid">
                <Grid.ColumnDefinitions><ColumnDefinition x:Name="SysPageCol0" Width="1.15*"/><ColumnDefinition x:Name="SysPageCol1" Width="*"/></Grid.ColumnDefinitions>
                <Grid.RowDefinitions><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/></Grid.RowDefinitions>
                <StackPanel x:Name="SysColumn" Grid.Column="0" Margin="0,0,20,0">
                  <Border Style="{StaticResource Card}" Padding="20,18,20,6">
                    <StackPanel>
@@SYSROWS@@
                    </StackPanel>
                  </Border>
                </StackPanel>
                <StackPanel x:Name="SysSideColumn" Grid.Column="1">
                  <Border x:Name="ShaderCard" Style="{StaticResource Card}" Margin="0,0,0,16" Padding="18,15">
                    <Grid>
                      <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                      <StackPanel VerticalAlignment="Center" Margin="0,0,14,0">
                        <WrapPanel VerticalAlignment="Center">
                          <Ellipse x:Name="ShaderDot" Width="10" Height="10" Fill="#4A5266" VerticalAlignment="Center" Margin="0,0,8,0"/>
                          <TextBlock Text="SHADER CACHE" Style="{StaticResource Caps}" VerticalAlignment="Center"/>
                          <Border x:Name="ShaderPill" Style="{StaticResource Pill}" Margin="10,0,0,0" VerticalAlignment="Center">
                            <TextBlock x:Name="ShaderPillText" Text="CHECKING" Style="{StaticResource PillText}"/>
                          </Border>
                          <Border x:Name="ShaderHashPill" Style="{StaticResource Pill}" Margin="6,0,0,0" VerticalAlignment="Center" Visibility="Collapsed">
                            <TextBlock x:Name="ShaderHashText" Text="" FontFamily="Consolas" FontSize="11" FontWeight="Bold"/>
                          </Border>
                        </WrapPanel>
                        <TextBlock x:Name="ShaderTitle" Text="Checking shader cache..." FontSize="14.5" FontWeight="SemiBold" TextWrapping="Wrap" Margin="0,6,0,0"/>
                        <TextBlock x:Name="ShaderDetail" Style="{StaticResource Muted}" FontSize="12.5" TextWrapping="Wrap" Margin="0,3,0,0" Visibility="Collapsed"/>
                      </StackPanel>
                      <Button x:Name="PreloadBtn" Grid.Column="1" Content="Prepare shaders now" Padding="14,8" VerticalAlignment="Center"
                              AutomationProperties.Name="Prepare shaders now"
                              ToolTip="Optional: prepare common shaders ahead of time from your game files without starting the game (same as PREPARE-SHADERS.cmd)"/>
                    </Grid>
                  </Border>
                  <Border x:Name="RecBox" Style="{StaticResource AccentCard}" Margin="0,0,0,14">
                    <Grid>
                      <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                      <StackPanel>
                        <TextBlock Text="RECOMMENDED FOR THIS PC" Style="{StaticResource Caps}" Foreground="#FBBF24"/>
                        <TextBlock x:Name="RecTitle" Text="Reading this PC..." FontSize="16" FontWeight="SemiBold" TextWrapping="Wrap" Margin="0,4,0,0"/>
                        <TextBlock x:Name="RecWhy" Style="{StaticResource Muted}" FontSize="13" Margin="0,4,0,0"/>
                      </StackPanel>
                      <Button x:Name="RecUse" Grid.Column="1" Style="{StaticResource AccentBtn}" Content="Use it" VerticalAlignment="Center" Margin="12,0,0,0" IsEnabled="False"/>
                    </Grid>
                  </Border>
                  <ItemsControl x:Name="CheckList" Margin="0,0,0,0">
                    <ItemsControl.ItemTemplate>
                      <DataTemplate>
                        <Border Style="{StaticResource WarnCard}" Margin="0,0,0,8">
                          <Grid><Grid.ColumnDefinitions><ColumnDefinition Width="24"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
                            <TextBlock Text="&#xE7BA;" FontFamily="Segoe MDL2 Assets" Foreground="#F5B94A" Margin="0,2,0,0"/>
                            <TextBlock Grid.Column="1" Text="{Binding}" TextWrapping="Wrap" FontSize="13" Foreground="#F1DDB8"/></Grid>
                        </Border>
                      </DataTemplate>
                    </ItemsControl.ItemTemplate>
                  </ItemsControl>
                </StackPanel>
              </Grid>
            </StackPanel>
          </ScrollViewer>

          <!-- SAVES -->
          <ScrollViewer x:Name="PageSaves" Visibility="Collapsed" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="26,20,26,26" Focusable="False">
            <StackPanel>
              <TextBlock Text="Saves" Style="{StaticResource H1}"/>
              <TextBlock Style="{StaticResource Muted}" Margin="0,3,0,16" Text="Import Xbox game saves from another install folder or an exported .zip archive. Existing saves are backed up automatically into save-backups before replacing, foreign XUID folders are remapped automatically, and your game settings (SettingsProfileSettings) are preserved."/>
              <Border Style="{StaticResource Card}" Margin="0,0,0,14">
                <StackPanel>
                  <TextBlock Text="Save locations" Style="{StaticResource H2}"/>
                  <TextBlock Text="SAVE FOLDER" Style="{StaticResource Caps}" Margin="0,12,0,4"/>
                  <Grid>
                    <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                    <TextBox x:Name="SavesPathText" Tag="readonly" FontFamily="Consolas" FontSize="13" VerticalContentAlignment="Center"/>
                    <Button x:Name="SavesOpenBtn" Grid.Column="1" Content="Open Save Folder" Margin="10,0,0,0"/>
                  </Grid>
                  <TextBlock Text="BACKUPS FOLDER" Style="{StaticResource Caps}" Margin="0,12,0,4"/>
                  <Grid>
                    <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                    <TextBox x:Name="BackupsPathText" Tag="readonly" FontFamily="Consolas" FontSize="13" VerticalContentAlignment="Center"/>
                    <Button x:Name="BackupsOpenBtn" Grid.Column="1" Content="Open Backups Folder" Margin="10,0,0,0"/>
                  </Grid>
                  <TextBlock x:Name="SavesInfoText" Style="{StaticResource Muted}" FontSize="13" Margin="2,10,0,0" Text="Checking save folder..."/>
                </StackPanel>
              </Border>
              <Border Style="{StaticResource Card}">
                <StackPanel>
                  <TextBlock Text="Import a save" Style="{StaticResource H2}"/>
                  <TextBlock Style="{StaticResource Muted}" FontSize="13" Margin="0,4,0,12" Text="Pick an install folder (or its data, 7952987A, saves, XUID, SCID, or containers folder) or a .zip archive exported by the F1 menu. Close the game before importing."/>
                  <WrapPanel Margin="0,0,0,10">
                    <Button x:Name="SavesImportFolderBtn" Style="{StaticResource AccentBtn}" Content="Import Save Folder" Margin="0,0,10,6" AutomationProperties.Name="Import Save Folder" ToolTip="Select a save folder and run victory.exe import-save"/>
                    <Button x:Name="SavesImportZipBtn" Style="{StaticResource AccentBtn}" Content="Import Save Zip" Margin="0,0,10,6" AutomationProperties.Name="Import Save Zip" ToolTip="Select a .zip save archive and run victory.exe import-save"/>
                  </WrapPanel>
                  <TextBlock x:Name="SavesStatus" Style="{StaticResource Muted}" FontSize="13" Margin="2,2,0,8" Text="Ready to import."/>
                  <TextBox x:Name="SavesOutput" Tag="readonly" FontFamily="Consolas" FontSize="12.5" TextWrapping="Wrap" AcceptsReturn="True" MinHeight="110" MaxHeight="260" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Auto" Padding="10,8" AutomationProperties.Name="Save import output"/>
                </StackPanel>
              </Border>
            </StackPanel>
          </ScrollViewer>

          <!-- MODS -->
          <ScrollViewer x:Name="PageMods" Visibility="Collapsed" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="26,20,26,26" Focusable="False">
            <StackPanel>
              <TextBlock Text="Mods" Style="{StaticResource H1}"/>
              <TextBlock Style="{StaticResource Muted}" Margin="0,3,0,16" Text="Native .dll and .asi mods are supported. Mods are other people's programs that run inside the game, so install only what you trust and use them in story mode, offline. If something breaks or crashes, switch mods off first and try again."/>

              <Border Style="{StaticResource Card}" Margin="0,0,0,14">
                <Grid>
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <StackPanel Margin="0,0,16,0" VerticalAlignment="Center">
                    <TextBlock Text="Load mods" Style="{StaticResource H2}"/>
                    <TextBlock x:Name="ModsMasterSub" Style="{StaticResource Muted}" FontSize="13" Margin="0,3,0,0" Text="On by default. Switch off to start the game without loading any mods (sets XIAOHU_NO_MODS=1 in victory-settings.txt)."/>
                  </StackPanel>
                  <ToggleButton x:Name="ModsLoadToggle" Grid.Column="1" Style="{StaticResource F1Toggle}" Content="On" IsChecked="True" VerticalAlignment="Center" AutomationProperties.Name="Load mods"/>
                </Grid>
              </Border>

              <Border x:Name="ModsDisabledBanner" Style="{StaticResource WarnCard}" Visibility="Collapsed" Margin="0,0,0,14">
                <TextBlock TextWrapping="Wrap" Foreground="#F1DDB8" FontSize="13" Text="Mods are currently switched off (XIAOHU_NO_MODS=1). No mods will load when you start the game until you switch Load mods back on."/>
              </Border>

              <Border x:Name="ModsFailBox" Style="{StaticResource WarnCard}" Visibility="Collapsed" Margin="0,0,0,14">
                <StackPanel>
                  <TextBlock x:Name="ModsFailTitle" FontWeight="SemiBold" Foreground="#F5C96B" FontSize="14" Text="Last run: mod failed to load"/>
                  <StackPanel x:Name="ModsFailHost" Margin="0,6,0,0"/>
                </StackPanel>
              </Border>

              <Border Style="{StaticResource Card}" Margin="0,0,0,14">
                <StackPanel>
                  <TextBlock Text="MODS FOLDER" Style="{StaticResource Caps}" Margin="0,0,0,6"/>
                  <Grid>
                    <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                    <TextBox x:Name="ModsPathText" Tag="readonly" FontFamily="Consolas" FontSize="13" VerticalContentAlignment="Center" AutomationProperties.Name="Mods folder path"/>
                    <Button x:Name="ModsOpenFolderBtn" Grid.Column="1" Content="Open mods folder" Margin="10,0,0,0"/>
                  </Grid>
                  <WrapPanel Margin="0,12,0,0">
                    <Button x:Name="ModsAddBtn" Style="{StaticResource AccentBtn}" Content="Add a mod..." Margin="0,0,10,6" AutomationProperties.Name="Add a mod" ToolTip="Install a .dll, .asi, or .zip mod into the mods folder"/>
                    <Button x:Name="ModsRefreshBtn" Content="Refresh" Margin="0,0,10,6"/>
                  </WrapPanel>
                  <TextBlock x:Name="ModsActionStatus" Style="{StaticResource Muted}" FontSize="13" Margin="2,4,0,0" Visibility="Collapsed"/>
                </StackPanel>
              </Border>

              <Border Style="{StaticResource Card}">
                <StackPanel>
                  <Grid Margin="0,0,0,8">
                    <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                    <TextBlock Text="Installed mods" Style="{StaticResource H2}" VerticalAlignment="Center"/>
                    <TextBlock x:Name="ModsCountText" Grid.Column="1" Style="{StaticResource Muted}" FontSize="13" VerticalAlignment="Center" Text="0 mods"/>
                  </Grid>
                  <TextBlock Style="{StaticResource Muted}" FontSize="12.5" Margin="0,0,0,10" Text="Shows top-level .dll and .asi files found across all mod folders in load order. Switching a mod off renames it to .off; Remove moves the file to removed-(date)."/>
                  <TextBlock x:Name="ModsEmptyText" Style="{StaticResource Muted}" FontSize="13" Margin="0,4,0,4" Text="No mods found yet. Click Add a mod... to install a .dll, .asi, or .zip file, or open the mods folder." Visibility="Collapsed"/>
                  <StackPanel x:Name="ModsListHost"/>
                </StackPanel>
              </Border>
            </StackPanel>
          </ScrollViewer>

          <!-- SETTINGS -->
          <!-- Filled from the Controller page of victory.exe's settings-schema (Show-PadPage). -->
          <ScrollViewer x:Name="PageController" Visibility="Collapsed" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="26,20,26,26" Focusable="False">
            <StackPanel>
              <TextBlock x:Name="PadTitle" Text="Controller" Style="{StaticResource H1}"/>
              <TextBlock x:Name="PadAbout" Style="{StaticResource Muted}" Margin="0,3,0,14" Text="Sticks, vibration, PlayStation controllers and what each button does."/>
              <Border x:Name="PadUnavailableBox" Style="{StaticResource WarnCard}" Margin="0,0,0,14">
                <TextBlock x:Name="PadUnavailableText" TextWrapping="Wrap" Foreground="#F1DDB8" FontSize="13" Text="The controller settings are read from victory.exe, which has not answered yet."/>
              </Border>
              <StackPanel x:Name="PadSectionsHost"/>
              <TextBlock x:Name="PadStatus" Style="{StaticResource Muted}" FontSize="12.5" Margin="4,2,0,0"/>
            </StackPanel>
          </ScrollViewer>
          <ScrollViewer x:Name="PageSettings" Visibility="Collapsed" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="26,20,26,26" Focusable="False">
            <StackPanel>
              <TextBlock Text="Settings" Style="{StaticResource H1}"/>
              <TextBlock Style="{StaticResource Muted}" Margin="0,3,0,14" Text="Mirrors the in-game F1 settings menu (loaded from victory.exe). Reads and writes victory-settings.txt so changes in either place show in the other; custom switches and comments are kept."/>
              <Border Style="{StaticResource Card}" Padding="14,12">
                <Grid>
                  <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <TextBlock Text="FILE" Style="{StaticResource Caps}" VerticalAlignment="Center" Margin="2,0,12,0"/>
                  <TextBox x:Name="SetPath" Grid.Column="1" Tag="readonly" FontFamily="Consolas" FontSize="13" VerticalContentAlignment="Center"/>
                  <Button x:Name="SetOpenFolder" Grid.Column="2" Content="Show in folder" Margin="10,0,0,0"/>
                  <Button x:Name="SetReload" Grid.Column="3" Content="Reload" Margin="8,0,0,0"/>
                </Grid>
              </Border>
              <TextBlock x:Name="SetFileState" Style="{StaticResource Muted}" FontSize="13" Margin="4,8,0,0"/>
              <Border x:Name="SetShaderBox" Style="{StaticResource Card}" Padding="14,10" Margin="0,10,0,0">
                <Grid>
                  <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <Ellipse x:Name="SetShaderDot" Width="10" Height="10" Fill="#4A5266" VerticalAlignment="Center" Margin="2,0,10,0"/>
                  <TextBlock x:Name="SetShaderText" Grid.Column="1" Text="Checking shader cache status..." TextWrapping="Wrap" FontSize="13" VerticalAlignment="Center" Foreground="#B9C0CE"/>
                  <Button x:Name="SetPreloadBtn" Grid.Column="2" Content="Prepare shaders now" Padding="12,6" Margin="12,0,0,0" VerticalAlignment="Center"
                          AutomationProperties.Name="Prepare shaders now"
                          ToolTip="Optional: prepare common shaders ahead of time for your current victory-settings.txt without starting the game"/>
                </Grid>
              </Border>
              <Border x:Name="PrebuildPrefBox" Style="{StaticResource Card}" Padding="14,10" Margin="0,10,0,0">
                <Grid>
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <StackPanel VerticalAlignment="Center" Margin="0,0,14,0">
                    <TextBlock Text="Shader build on Play" FontSize="14" FontWeight="SemiBold" Foreground="#E9ECF2"/>
                    <TextBlock Style="{StaticResource Muted}" FontSize="12.5" TextWrapping="Wrap" Margin="0,2,0,0" Text="What happens after you press Play when shaders are not fully built for this GPU, driver, or version (saved in launcher.ini)."/>
                  </StackPanel>
                  <ComboBox x:Name="PrebuildPrefCombo" Grid.Column="1" Style="{StaticResource F1Combo}" VerticalAlignment="Center" AutomationProperties.Name="Shader build on Play">
                    <ComboBoxItem Content="Ask every time" Tag="ask"/>
                    <ComboBoxItem Content="Build all shaders first" Tag="all"/>
                    <ComboBoxItem Content="Build the common ones" Tag="common"/>
                    <ComboBoxItem Content="Play now" Tag="now"/>
                  </ComboBox>
                </Grid>
              </Border>
              <Border x:Name="CloseOnPlayBox" Style="{StaticResource Card}" Padding="16,12" Margin="0,10,0,0">
                <Grid>
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <StackPanel VerticalAlignment="Center" Margin="0,0,14,0">
                    <TextBlock Text="Close the launcher while playing" FontSize="14" FontWeight="SemiBold" Foreground="#EEF2F8"/>
                    <TextBlock Style="{StaticResource Muted}" FontSize="12.5" TextWrapping="Wrap" Margin="0,2,0,0" Text="Exits the launcher once the game window opens so it stays out of the way. Open the launcher again anytime for the last run's result and Report (saved in launcher.ini)."/>
                  </StackPanel>
                  <CheckBox x:Name="CloseOnPlayChk" Grid.Column="1" Style="{StaticResource DarkCheck}" IsChecked="True" VerticalAlignment="Center"
                            Content="On" AutomationProperties.Name="Close the launcher while playing"/>
                </Grid>
              </Border>
              <Border x:Name="FlipCoverBox" Style="{StaticResource Card}" Padding="16,12" Margin="0,10,0,0">
                <StackPanel>
                  <CheckBox x:Name="FlipCoverChk" Style="{StaticResource DarkCheck}" IsChecked="True"
                            Content="Let the game fill the screen (recommended)"
                            AutomationProperties.Name="Let the game fill the screen (recommended)"
                            ToolTip="With Window mode on Automatic the game may fill the screen by itself, with black bars where the picture has another shape. Untick and it always opens in a window (XIAOHU_FLIP_COVER=0). Full screen chosen in Window mode is not affected."/>
                  <TextBlock Style="{StaticResource Muted}" FontSize="12.5" Margin="28,3,0,0" Text="Smoother, above all with frame generation: Windows then shows every picture as it comes. There are black bars where the picture has another shape than the screen. Untick for a window at every start, or choose Window under Settings &gt; Window mode (saved in launcher.ini)."/>
                  <!-- 9 Dec 2026: the owner chose the RAM hybrid (16 GB profile) over the shader swap cap; the box is hidden and Play never passes the cap. -->
                  <StackPanel Visibility="Collapsed">
                    <CheckBox x:Name="PipeLruCapChk" Style="{StaticResource DarkCheck}" IsChecked="False" Margin="0,8,0,0"
                              AutomationProperties.Name="Use less RAM for shaders (beta)"
                              ToolTip="Keeps fewer compiled shaders in memory and reloads them from the SSD cache (XIAOHU_PIPELINE_LRU_CAP=2000). Helps 16 GB PCs; available on NVIDIA cards with the shader cache on an SSD.">
                      <TextBlock TextWrapping="Wrap" Text="Use less RAM for shaders (beta) - keeps fewer compiled shaders in memory and reloads them from the SSD cache; helps 16 GB PCs"/>
                    </CheckBox>
                    <TextBlock x:Name="PipeLruCapReason" Style="{StaticResource Muted}" FontSize="12" Margin="28,2,0,0" Visibility="Collapsed"/>
                  </StackPanel>
                </StackPanel>
              </Border>
              <Border x:Name="StrayBox" Style="{StaticResource WarnCard}" Visibility="Collapsed" Margin="0,10,0,0">
                <Grid>
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <TextBlock x:Name="StrayText" TextWrapping="Wrap" Foreground="#F1DDB8" FontSize="13" VerticalAlignment="Center"/>
                  <Button x:Name="StrayMerge" Grid.Column="1" Content="Move its lines in" Margin="12,0,0,0" VerticalAlignment="Center"/>
                </Grid>
              </Border>
              <Border x:Name="F1UnavailableBox" Style="{StaticResource WarnCard}" Visibility="Collapsed" Margin="0,14,0,0">
                <Grid>
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <StackPanel Margin="0,0,12,0">
                    <TextBlock Text="F1 settings menu unavailable" FontWeight="SemiBold" Foreground="#F5C96B" FontSize="14.5"/>
                    <TextBlock x:Name="F1UnavailableText" TextWrapping="Wrap" Foreground="#F1DDB8" FontSize="13" Margin="0,4,0,0" Text="victory.exe was not found or did not return its settings definition. Only Play controls are available until the engine is built or extracted."/>
                  </StackPanel>
                  <Button x:Name="F1RetryBtn" Grid.Column="1" Content="Retry" VerticalAlignment="Center"/>
                </Grid>
              </Border>
              <StackPanel x:Name="F1MirrorPanel" Margin="0,14,0,0" Visibility="Collapsed">
                <Grid Margin="0,0,0,8">
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <WrapPanel x:Name="F1TabBar" VerticalAlignment="Center"/>
                  <Grid Grid.Column="1" MinWidth="240" MaxWidth="320" VerticalAlignment="Center" Margin="12,0,0,0">
                    <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                    <Grid>
                      <TextBox x:Name="F1SearchBox" FontSize="13" Padding="10,6" VerticalContentAlignment="Center" AutomationProperties.Name="Filter settings"/>
                      <TextBlock x:Name="F1SearchHint" Text="Filter settings..." Foreground="#6B7385" FontSize="13" Margin="12,0,10,0" VerticalAlignment="Center" IsHitTestVisible="False"/>
                    </Grid>
                    <Button x:Name="F1SearchClear" Grid.Column="1" Style="{StaticResource GhostBtn}" Content="Clear" Padding="10,5" Margin="4,0,0,0" Visibility="Collapsed"/>
                  </Grid>
                </Grid>
                <Grid Margin="2,0,0,12">
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <TextBlock x:Name="F1PageAbout" Style="{StaticResource Muted}" FontSize="13"/>
                  <TextBlock x:Name="F1SearchCount" Grid.Column="1" Style="{StaticResource Muted}" FontSize="12.5" Margin="12,0,2,0" VerticalAlignment="Center"/>
                </Grid>
                <Border x:Name="F1SearchEmpty" Style="{StaticResource Card}" Visibility="Collapsed" Margin="0,0,0,12">
                  <TextBlock Text="No settings on this page match your filter." Style="{StaticResource Muted}" FontSize="13"/>
                </Border>
                <StackPanel x:Name="F1SectionsHost"/>
              </StackPanel>
              <Expander x:Name="AdvancedExpander" Style="{StaticResource F1Expander}" Header="Advanced switches &amp; raw victory-settings.txt" IsExpanded="False">
              <Grid x:Name="SetGrid" Margin="0,12,0,0">
                <Grid.ColumnDefinitions><ColumnDefinition x:Name="SetCol0" Width="*"/><ColumnDefinition x:Name="SetCol1" Width="380"/></Grid.ColumnDefinitions>
                <Grid.RowDefinitions><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/></Grid.RowDefinitions>
                <Border x:Name="SetLeft" Style="{StaticResource Card}" Margin="0,0,16,0" VerticalAlignment="Top">
                  <DockPanel>
                    <TextBlock DockPanel.Dock="Top" Text="Lines in the file" Style="{StaticResource H2}"/>
                    <TextBlock DockPanel.Dock="Top" x:Name="SetCount" Style="{StaticResource Muted}" FontSize="13" Margin="0,3,0,10"/>
                    <TextBlock DockPanel.Dock="Bottom" Style="{StaticResource Muted}" FontSize="12.5" Margin="0,10,0,0" Text="Select a line to change or remove it. NAME= with nothing after it puts that switch back to its default."/>
                    <Grid>
                    <TextBlock x:Name="SetEmpty" Text="No lines here. What was chosen in the game's F1 menu still counts; Reset to defaults clears that too." Style="{StaticResource Muted}" Margin="10,8,0,0" Visibility="Collapsed"/>
                    <ListBox x:Name="SetList" MinHeight="280" MaxHeight="560" Background="Transparent" BorderThickness="0" ScrollViewer.HorizontalScrollBarVisibility="Disabled">
                      <ListBox.ItemTemplate>
                        <DataTemplate>
                          <Grid>
                            <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                            <StackPanel>
                              <TextBlock FontFamily="Consolas" FontSize="13.5" TextWrapping="Wrap"><Run Text="{Binding Name, Mode=OneWay}" Foreground="#E9ECF2"/><Run Text=" = " Foreground="#6B7385"/><Run Text="{Binding Shown, Mode=OneWay}" Foreground="#FCD34D"/></TextBlock>
                              <TextBlock Text="{Binding Note, Mode=OneWay}" FontSize="12" Foreground="#E0B060" TextWrapping="Wrap">
                                <TextBlock.Style><Style TargetType="TextBlock"><Style.Triggers><DataTrigger Binding="{Binding Note}" Value=""><Setter Property="Visibility" Value="Collapsed"/></DataTrigger></Style.Triggers></Style></TextBlock.Style>
                              </TextBlock>
                            </StackPanel>
                            <Border Grid.Column="1" CornerRadius="6" Background="#232838" Padding="7,1" VerticalAlignment="Top" Margin="10,1,0,0"><TextBlock Text="{Binding Kind, Mode=OneWay}" FontSize="11" FontWeight="Bold" Foreground="#B9C0CE"/></Border>
                          </Grid>
                        </DataTemplate>
                      </ListBox.ItemTemplate>
                    </ListBox>
                    </Grid>
                  </DockPanel>
                </Border>
                <StackPanel x:Name="SetRight" Grid.Column="1">
                  <Border Style="{StaticResource Card}">
                    <StackPanel>
                      <TextBlock Text="Add or change a line" Style="{StaticResource H2}"/>
                      <TextBlock Text="NAME" Style="{StaticResource Caps}" Margin="0,12,0,4"/>
                      <TextBox x:Name="SetName" FontFamily="Consolas" FontSize="13.5" CharacterCasing="Upper" AutomationProperties.Name="Setting name"/>
                      <TextBlock Text="VALUE (EMPTY: BACK TO THE DEFAULT)" Style="{StaticResource Caps}" Margin="0,10,0,4"/>
                      <TextBox x:Name="SetValue" FontFamily="Consolas" FontSize="13.5" AutomationProperties.Name="Setting value"/>
                      <WrapPanel Margin="0,12,0,0">
                        <Button x:Name="SetAdd" Style="{StaticResource AccentBtn}" Content="Add / change" Margin="0,0,8,6"/>
                        <Button x:Name="SetRemove" Content="Remove selected" Margin="0,0,8,6" IsEnabled="False"/>
                        <Button x:Name="SetClear" Style="{StaticResource GhostBtn}" Content="Clear" Margin="0,0,0,6"/>
                      </WrapPanel>
                    </StackPanel>
                  </Border>
                  <Border Style="{StaticResource Card}" Margin="0,14,0,0">
                    <StackPanel>
                      <TextBlock Text="Paste lines" Style="{StaticResource H2}"/>
                      <TextBlock Style="{StaticResource Muted}" FontSize="13" Margin="0,4,0,8" Text="One NAME=value a line, as you were sent them, e.g. XIAOHU_HDR=1. Lines starting with # are skipped. NAME= with no value: back to the default."/>
                      <TextBox x:Name="PasteBox" AcceptsReturn="True" TextWrapping="NoWrap" MinHeight="100" MaxHeight="220" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Auto" FontFamily="Consolas" FontSize="13" AutomationProperties.Name="Lines to paste"/>
                      <WrapPanel Margin="0,10,0,0">
                        <Button x:Name="PasteCheck" Content="Check" Margin="0,0,8,6"/>
                        <Button x:Name="PasteAdd" Style="{StaticResource AccentBtn}" Content="Add these lines" Margin="0,0,0,6"/>
                      </WrapPanel>
                      <TextBlock x:Name="PasteResult" TextWrapping="Wrap" FontSize="13" Foreground="#B9C0CE"/>
                    </StackPanel>
                  </Border>
                  <Border Style="{StaticResource Card}" Margin="0,14,0,0">
                    <StackPanel>
                      <TextBlock Text="Tester presets" Style="{StaticResource H2}"/>
                      <TextBlock Style="{StaticResource Muted}" FontSize="13" Margin="0,4,0,10" Text="None is on. A click adds its line to the file; remove it again in the list."/>
                      <WrapPanel x:Name="PresetPanel">
@@PRESETS@@
                      </WrapPanel>
                    </StackPanel>
                  </Border>
                  <Border Style="{StaticResource Card}" Margin="0,14,0,0">
                    <StackPanel>
                      <TextBlock x:Name="SetResetTitle" Text="Reset to defaults" Style="{StaticResource H2}"/>
                      <TextBlock x:Name="SetResetAbout" Text="@@RESETABOUT@@" Style="{StaticResource Muted}" FontSize="13" Margin="0,4,0,10"/>
                      <Button x:Name="SetReset" Style="{StaticResource DangerBtn}" Content="Reset to defaults" HorizontalAlignment="Left"/>
                    </StackPanel>
                  </Border>
                </StackPanel>
              </Grid>
              </Expander>
              <TextBlock x:Name="SetStatus" TextWrapping="Wrap" FontSize="13" Foreground="#FBBF24" Margin="4,12,0,0"/>
            </StackPanel>
          </ScrollViewer>

          <!-- REPORT -->
          <Grid x:Name="PageReport" Visibility="Collapsed" Margin="26,20,26,26">
            <Grid.RowDefinitions><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/><RowDefinition Height="*"/></Grid.RowDefinitions>
            <TextBlock Text="Report" Style="{StaticResource H1}"/>
            <TextBlock Grid.Row="1" Style="{StaticResource Muted}" Margin="0,3,0,0" Text="A short report of the last run and this PC for whoever helps you: the same as REPORT.cmd. No user name, computer name or folder paths are in it. It is also saved as victory-report.txt and put on the clipboard."/>
            <WrapPanel Grid.Row="2" Margin="0,14,0,12">
              <Button x:Name="RepMake" Style="{StaticResource AccentBtn}" Content="Make the report" Margin="0,0,8,0"/>
              <Button x:Name="RepCopy" Content="Copy" IsEnabled="False" Margin="0,0,12,0"/>
              <TextBlock x:Name="RepStatus" Style="{StaticResource Muted}" VerticalAlignment="Center" FontSize="13"/>
            </WrapPanel>
            <TextBox x:Name="RepText" Grid.Row="3" Tag="readonly" FontFamily="Consolas" FontSize="13" TextWrapping="NoWrap" AcceptsReturn="True"
                     VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Auto" Padding="12,10" AutomationProperties.Name="Report text"/>
          </Grid>

          <!-- HELP -->
          <ScrollViewer x:Name="PageHelp" Visibility="Collapsed" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Padding="26,20,26,26" Focusable="False">
            <StackPanel>
              <TextBlock Text="Help" Style="{StaticResource H1}"/>
              <TextBlock Style="{StaticResource Muted}" Margin="0,3,0,16" Text="The guides that came with this folder, and where the game writes its logs."/>
              <WrapPanel>
                <Button x:Name="TileLogs" Style="{StaticResource TileBtn}">
                  <StackPanel><TextBlock Text="&#xE838;" FontFamily="Segoe MDL2 Assets" FontSize="20" Foreground="#F59E0B"/><TextBlock Text="Logs folder" FontWeight="SemiBold" FontSize="15" Margin="0,8,0,0"/><TextBlock Text="%LOCALAPPDATA%\victory\logs" Style="{StaticResource Muted}" FontSize="12.5"/></StackPanel>
                </Button>
                <Button x:Name="TileGuide" Style="{StaticResource TileBtn}">
                  <StackPanel><TextBlock Text="&#xE7C3;" FontFamily="Segoe MDL2 Assets" FontSize="20" Foreground="#F59E0B"/><TextBlock Text="How to run" FontWeight="SemiBold" FontSize="15" Margin="0,8,0,0"/><TextBlock x:Name="TileGuideSub" Text="HOW-TO-RUN.md" Style="{StaticResource Muted}" FontSize="12.5"/></StackPanel>
                </Button>
                <Button x:Name="TileKbm" Style="{StaticResource TileBtn}">
                  <StackPanel><TextBlock Text="&#xE765;" FontFamily="Segoe MDL2 Assets" FontSize="20" Foreground="#F59E0B"/><TextBlock Text="Keyboard and mouse" FontWeight="SemiBold" FontSize="15" Margin="0,8,0,0"/><TextBlock x:Name="TileKbmSub" Text="docs\controls-and-input.md" Style="{StaticResource Muted}" FontSize="12.5"/></StackPanel>
                </Button>
                <Button x:Name="TileFolder" Style="{StaticResource TileBtn}">
                  <StackPanel><TextBlock Text="&#xE8B7;" FontFamily="Segoe MDL2 Assets" FontSize="20" Foreground="#F59E0B"/><TextBlock Text="This folder" FontWeight="SemiBold" FontSize="15" Margin="0,8,0,0"/><TextBlock Text="Where Xiaohu-Launcher.cmd is" Style="{StaticResource Muted}" FontSize="12.5"/></StackPanel>
                </Button>
              </WrapPanel>
              <Border Style="{StaticResource Card}" Margin="0,4,12,14">
                <StackPanel>
                  <TextBlock Text="In the game" Style="{StaticResource H2}"/>
                  <TextBlock Style="{StaticResource Muted}" Margin="0,6,0,0" Text="F1: the settings menu (arrow keys pick and change, Enter does it). Its SAVE AND RESTART starts the game again by itself; the console window then closes, and the launcher comes back when the game has ended."/>
                  <TextBlock Style="{StaticResource Muted}" Margin="0,6,0,0" Text="F9: the stats panel (frame rate, frame generation, memory)."/>
                  <TextBlock Style="{StaticResource Muted}" Margin="0,6,0,0" Text="Keep the console window open while playing: it shows the game's messages, and closing it ends the game."/>
                </StackPanel>
              </Border>
              <Border Style="{StaticResource Card}" Margin="0,0,12,14">
                <StackPanel>
                  <TextBlock Text="In this window" Style="{StaticResource H2}"/>
                  <TextBlock Style="{StaticResource Muted}" Margin="0,6,0,0" Text="Ctrl+1 to Ctrl+8 (or Alt+P, Alt+C, Alt+V, Alt+M, Alt+O, Alt+S, Alt+R, Alt+H): the pages. Ctrl+Enter: PLAY. F5: read this PC again. Tab moves between controls, the arrow keys between the modes, Space or Enter presses."/>
                </StackPanel>
              </Border>
              <Border Style="{StaticResource Card}" Margin="0,0,12,0">
                <StackPanel>
                  <TextBlock Text="The console launchers still work" Style="{StaticResource H2}"/>
                  <TextBlock Style="{StaticResource Muted}" Margin="0,6,0,0" Text="PLAY_FRAMEGEN.cmd (the same modes as a menu), PLAY_16GB.cmd (the 16 GB RAM profile) and REPORT.cmd (the report) do what @@LAUNCHER_TITLE@@ does. @@LAUNCHER_TITLE@@ starts them for you."/>
                </StackPanel>
              </Border>
            </StackPanel>
          </ScrollViewer>
        </Grid>
      </Grid>

      <!-- Status bar -->
      <Border Grid.Row="2" Background="#080A0F" BorderBrush="#1A202D" BorderThickness="0,1,0,0" Padding="18,7">
        <Grid>
          <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
          <TextBlock x:Name="StatusText" Foreground="#98A2B3" FontSize="12.5" TextTrimming="CharacterEllipsis" VerticalAlignment="Center" Text="Ready."/>
          <StackPanel Grid.Column="1" Orientation="Horizontal" Margin="16,0,0,0">
            <Ellipse x:Name="GameDot" Width="8" Height="8" Fill="#4A5266" VerticalAlignment="Center"/>
            <TextBlock x:Name="GameState" Text="Game not running" Margin="8,0,0,0" FontSize="12.5" Foreground="#98A2B3" VerticalAlignment="Center"/>
          </StackPanel>
        </Grid>
      </Border>

      <!-- Shader prebuild choice & live progress overlay (shown after pressing Play when shaders are not fully built) -->
      <Grid x:Name="PrebuildOverlay" Grid.RowSpan="3" Background="#CC07090E" Visibility="Collapsed" Panel.ZIndex="90">
        <ScrollViewer VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" VerticalAlignment="Center" HorizontalAlignment="Center" Margin="24" Focusable="False">
          <Border x:Name="PrebuildCard" Width="640" MaxWidth="660" CornerRadius="16" Background="#131720" BorderBrush="#4A3716" BorderThickness="1.5" Padding="24,22">
            <Border.Effect><DropShadowEffect Color="#000000" BlurRadius="32" ShadowDepth="0" Opacity="0.7"/></Border.Effect>
            <Grid>
              <!-- Choice Panel -->
              <StackPanel x:Name="PrebuildChoicePanel">
                <TextBlock Text="SHADERS BEFORE PLAYING" Style="{StaticResource Caps}" Foreground="#FBBF24"/>
                <TextBlock Text="Prepare shaders before playing?" FontSize="20" FontWeight="Bold" Foreground="#F8FAFC" Margin="0,4,0,0" TextWrapping="Wrap"/>
                <TextBlock x:Name="PbReason" Style="{StaticResource Muted}" FontSize="13" Margin="0,6,0,14" TextWrapping="Wrap" Text="Shaders are not fully built yet for this GPU, driver, and version."/>
                <Border x:Name="PbDiskWarnBox" Style="{StaticResource WarnCard}" Visibility="Collapsed" Margin="0,0,0,12">
                  <TextBlock x:Name="PbDiskWarnText" TextWrapping="Wrap" FontSize="12.5" Foreground="#F1DDB8"/>
                </Border>
                <RadioButton x:Name="PbOptAll" Style="{StaticResource PrebuildOption}" GroupName="PrebuildChoice" Tag="all">
                  <StackPanel>
                    <TextBlock x:Name="PbOptAllTitle" Text="Build all shaders first" FontSize="15" FontWeight="SemiBold" Foreground="#F8FAFC" TextWrapping="Wrap"/>
                    <TextBlock x:Name="PbOptAllDesc" Style="{StaticResource Muted}" FontSize="12.5" Margin="0,3,0,0" TextWrapping="Wrap" Text="Smoothest: nothing is built while you play; about 7 minutes on this PC, once per driver or version change."/>
                  </StackPanel>
                </RadioButton>
                <RadioButton x:Name="PbOptCommon" Style="{StaticResource PrebuildOption}" GroupName="PrebuildChoice" Tag="common" IsChecked="True">
                  <StackPanel>
                    <WrapPanel VerticalAlignment="Center">
                      <TextBlock x:Name="PbOptCommonTitle" Text="Build the common ones" FontSize="15" FontWeight="SemiBold" Foreground="#F8FAFC" VerticalAlignment="Center"/>
                      <Border Style="{StaticResource PillAccent}" Margin="10,0,0,0" VerticalAlignment="Center">
                        <TextBlock Text="RECOMMENDED" Style="{StaticResource PillText}"/>
                      </Border>
                    </WrapPanel>
                    <TextBlock x:Name="PbOptCommonDesc" Style="{StaticResource Muted}" FontSize="12.5" Margin="0,3,0,0" TextWrapping="Wrap" Text="about 2 minutes: what a normal session uses; the rest when first seen."/>
                  </StackPanel>
                </RadioButton>
                <RadioButton x:Name="PbOptNow" Style="{StaticResource PrebuildOption}" GroupName="PrebuildChoice" Tag="now">
                  <StackPanel>
                    <TextBlock x:Name="PbOptNowTitle" Text="Play now" FontSize="15" FontWeight="SemiBold" Foreground="#F8FAFC" TextWrapping="Wrap"/>
                    <TextBlock x:Name="PbOptNowDesc" Style="{StaticResource Muted}" FontSize="12.5" Margin="0,3,0,0" TextWrapping="Wrap" Text="Shortest wait; some things appear late the first time."/>
                  </StackPanel>
                </RadioButton>
                <CheckBox x:Name="PbRememberChk" Style="{StaticResource DarkCheck}" Margin="2,4,0,16" Content="Remember my choice (changeable in Settings)"/>
                <Grid>
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <TextBlock Text="Runs at below-normal priority leaving CPU cores free." Style="{StaticResource Muted}" FontSize="12" VerticalAlignment="Center" TextWrapping="Wrap" Margin="0,0,12,0"/>
                  <Button x:Name="PbCancelBtn" Grid.Column="1" Content="Cancel" Padding="18,9" Margin="0,0,10,0"/>
                  <Button x:Name="PbContinueBtn" Grid.Column="2" Style="{StaticResource AccentBtn}" Content="Continue" Padding="22,9"/>
                </Grid>
              </StackPanel>

              <!-- Optional Standalone Prepare Shaders Confirmation Panel (does not start the game) -->
              <StackPanel x:Name="PrebuildPreparePanel" Visibility="Collapsed">
                <TextBlock Text="OPTIONAL: PREPARE SHADERS AHEAD OF TIME" Style="{StaticResource Caps}" Foreground="#FBBF24"/>
                <TextBlock Text="Prepare shaders now?" FontSize="20" FontWeight="Bold" Foreground="#F8FAFC" Margin="0,4,0,0" TextWrapping="Wrap"/>
                <TextBlock x:Name="PrepIntro" Style="{StaticResource Muted}" FontSize="13" Margin="0,6,0,14" TextWrapping="Wrap"
                           Text="Builds ~8,600 common shaders from your own game files (shaders.rpf) so your first session does not stutter. Does not start the game -- skip this anytime and just click PLAY."/>
                <Border Background="#0E121A" BorderBrush="#222938" BorderThickness="1" CornerRadius="10" Padding="14,12" Margin="0,0,0,12">
                  <StackPanel>
                    <TextBlock Text="ESTIMATED TIME" Style="{StaticResource Caps}"/>
                    <TextBlock x:Name="PrepEstTime" Text="Estimating..." FontSize="14.5" FontWeight="SemiBold" Foreground="#3FCF8E" Margin="0,3,0,10" TextWrapping="Wrap"/>
                    <TextBlock Text="DISK SPACE NEEDED (DRIVER + APP SHADER CACHE)" Style="{StaticResource Caps}"/>
                    <TextBlock x:Name="PrepDiskSpace" Text="Checking drives..." FontSize="13.5" FontWeight="SemiBold" Foreground="#F8FAFC" Margin="0,3,0,10" TextWrapping="Wrap"/>
                    <TextBlock Text="MEMORY &amp; CPU LIMIT" Style="{StaticResource Caps}"/>
                    <TextBlock x:Name="PrepRamCap" Text="Capped to stay under ~half of physical RAM, below-normal priority." Style="{StaticResource Muted}" FontSize="12.5" Margin="0,3,0,0" TextWrapping="Wrap"/>
                  </StackPanel>
                </Border>
                <Border x:Name="PrepDiskWarnBox" Style="{StaticResource WarnCard}" Visibility="Collapsed" Margin="0,0,0,12">
                  <TextBlock x:Name="PrepDiskWarnText" TextWrapping="Wrap" FontSize="12.5" Foreground="#F1DDB8"/>
                </Border>
                <Grid>
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <TextBlock Text="Cancel anytime: shaders already built stay saved on disk for next time." Style="{StaticResource Muted}" FontSize="12" VerticalAlignment="Center" TextWrapping="Wrap" Margin="0,0,12,0"/>
                  <Button x:Name="PrepSkipBtn" Grid.Column="1" Content="Skip" Padding="18,9" Margin="0,0,10,0"/>
                  <Button x:Name="PrepStartBtn" Grid.Column="2" Style="{StaticResource AccentBtn}" Content="Prepare shaders now" Padding="20,9"/>
                </Grid>
              </StackPanel>

              <!-- Progress Panel -->
              <StackPanel x:Name="PrebuildProgressPanel" Visibility="Collapsed">
                <TextBlock Text="BUILDING SHADERS" Style="{StaticResource Caps}" Foreground="#FBBF24"/>
                <TextBlock x:Name="PbProgTitle" Text="Building shaders..." FontSize="20" FontWeight="Bold" Foreground="#F8FAFC" Margin="0,4,0,0" TextWrapping="Wrap"/>
                <TextBlock x:Name="PbProgSub" Style="{StaticResource Muted}" FontSize="13" Margin="0,6,0,16" TextWrapping="Wrap" Text="Running at below-normal priority so your PC stays responsive. The game starts by itself when done."/>
                <ProgressBar x:Name="PbProgBar" Style="{StaticResource PrebuildBar}" Minimum="0" Maximum="100" Value="0" Margin="0,0,0,14"/>
                <Border Background="#0E121A" BorderBrush="#222938" BorderThickness="1" CornerRadius="10" Padding="14,12" Margin="0,0,0,12">
                  <Grid>
                    <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="*"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
                    <StackPanel Grid.Column="0" Margin="0,0,8,0">
                      <TextBlock Text="PROGRESS" Style="{StaticResource Caps}"/>
                      <TextBlock x:Name="PbProgCount" Text="Starting..." FontSize="15" FontWeight="SemiBold" Foreground="#F8FAFC" Margin="0,4,0,0" TextWrapping="Wrap"/>
                    </StackPanel>
                    <StackPanel Grid.Column="1" Margin="8,0,8,0">
                      <TextBlock Text="RATE" Style="{StaticResource Caps}"/>
                      <TextBlock x:Name="PbProgRate" Text="--" FontSize="15" FontWeight="SemiBold" Foreground="#FCD34D" Margin="0,4,0,0" TextWrapping="Wrap"/>
                    </StackPanel>
                    <StackPanel Grid.Column="2" Margin="8,0,0,0">
                      <TextBlock Text="TIME LEFT" Style="{StaticResource Caps}"/>
                      <TextBlock x:Name="PbProgEta" Text="Estimating..." FontSize="15" FontWeight="SemiBold" Foreground="#3FCF8E" Margin="0,4,0,0" TextWrapping="Wrap"/>
                    </StackPanel>
                  </Grid>
                </Border>
                <TextBlock x:Name="PbProgDetail" Style="{StaticResource Muted}" FontSize="12.5" TextWrapping="Wrap" Margin="2,0,0,10" Text="Preparing shader pipeline list..."/>
                <Border x:Name="PbProgWarnBox" Style="{StaticResource WarnCard}" Visibility="Collapsed" Margin="0,0,0,12">
                  <TextBlock x:Name="PbProgWarnText" TextWrapping="Wrap" FontSize="12.5" Foreground="#F1DDB8"/>
                </Border>
                <Grid Margin="0,6,0,0">
                  <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
                  <TextBlock Text="Cancel keeps everything already built. The next start continues where this stopped." Style="{StaticResource Muted}" FontSize="12" VerticalAlignment="Center" TextWrapping="Wrap" Margin="0,0,14,0"/>
                  <StackPanel Grid.Column="1" Orientation="Horizontal">
                    <Button x:Name="PbProgPlayBtn" Content="Play now (common ready)" Padding="16,9" Margin="0,0,8,0" Visibility="Collapsed"/>
                    <Button x:Name="PbProgCancelBtn" Content="Cancel (keep progress)" Padding="16,9"/>
                  </StackPanel>
                </Grid>
              </StackPanel>
            </Grid>
          </Border>
        </ScrollViewer>
      </Grid>
    </Grid>
  </Border>
</Window>
'@

$Xaml = $Xaml.Replace('@@LAUNCHER_TITLE@@', (ConvertTo-XmlText $script:LauncherTitle))
$Xaml = $Xaml.Replace('@@XIAOHU_BRAND@@', (ConvertTo-XmlText $script:XiaohuBrand))
$Xaml = $Xaml.Replace('@@SYSROWS@@', (($SysRows | ForEach-Object { New-SysRowXaml $_ }) -join "`r`n"))
$Xaml = $Xaml.Replace('@@MODECARDS@@', (($Modes | ForEach-Object { New-ModeCardXaml $_ }) -join "`r`n"))
$Xaml = $Xaml.Replace('@@PRESETS@@', $presetXaml)
$Xaml = $Xaml.Replace('@@RESETABOUT@@', (ConvertTo-XmlText $ResetEnglish.about))

try {
    $window = [Windows.Markup.XamlReader]::Parse($Xaml)
    # Read-only text boxes are set here, not in the XAML: one player's Windows refused IsReadOnly in the XAML
    # ("Cannot set unknown member 'System.Windows.Controls.TextBox.IsReadOnly'") and the whole window failed to build.
    foreach ($roName in 'SavesPathText', 'BackupsPathText', 'SavesOutput', 'ModsPathText', 'SetPath', 'RepText') {
        try { $roBox = $window.FindName($roName); if ($roBox) { $roBox.IsReadOnly = $true; $roBox.Background = [Windows.Media.BrushConverter]::new().ConvertFrom('#10141D') } } catch { }
    }
} catch {
    Show-Fatal "The launcher window could not be built: $($_.Exception.Message)`r`nPLAY_FRAMEGEN.cmd still works."
    exit 1
}
$launcherIcon = Get-LauncherIconSource (Join-Path $repo 'assets\xiaohu.ico')
if ($null -ne $launcherIcon) {
    try { $window.Icon = $launcherIcon } catch { }
}
$ui = @{}
foreach ($m in [regex]::Matches($Xaml, 'x:Name="([A-Za-z0-9_]+)"')) {
    $n = $m.Groups[1].Value
    $el = $window.FindName($n)
    if ($null -ne $el) { $ui[$n] = $el }
}
$headerIcon = Get-LauncherIconSource (Join-Path $repo 'assets\xiaohu.png')
if ($null -eq $headerIcon) { $headerIcon = $launcherIcon }
if ($null -ne $headerIcon -and $ui.HeaderAppIcon) {
    try {
        $ui.HeaderAppIcon.Source = $headerIcon
        $ui.HeaderAppIcon.Visibility = 'Visible'
        if ($ui.HeaderFallbackIcon) { $ui.HeaderFallbackIcon.Visibility = 'Collapsed' }
    } catch { }
}

# ---- Window helpers ---------------------------------------------------------------------------------------------

$BrushConv = New-Object Windows.Media.BrushConverter
function New-Brush([string]$Hex) { $b = $BrushConv.ConvertFromString($Hex); $b.Freeze(); $b }
$Brush = @{ ok = (New-Brush '#3FCF8E'); warn = (New-Brush '#F5B94A'); bad = (New-Brush '#FF6B6B'); none = (New-Brush '#4A5266'); accent = (New-Brush '#F59E0B')
    badge = (New-Brush '#1D2434'); dark = (New-Brush '#090C12'); white = (New-Brush '#FFFFFF'); text = (New-Brush '#EEF2F8'); run = (New-Brush '#3FCF8E')
    cardBg = (New-Brush '#121722'); cardBd = (New-Brush '#1F2738')
    okBg = (New-Brush '#0E2119'); okBd = (New-Brush '#245842')
    warnBg = (New-Brush '#211B11'); warnBd = (New-Brush '#5A4520'); warnText = (New-Brush '#F1DDB8')
    infoBg = (New-Brush '#1A150D'); infoBd = (New-Brush '#5C4114'); muted = (New-Brush '#93A0B6') }

function Set-Status([string]$Text) { if ($ui.StatusText) { $ui.StatusText.Text = $Text } }

function Set-Row([string]$Id, [string]$State, [string]$Value, [string]$Sub) {
    $ui["Dot$Id"].Fill = $Brush[$State]
    $ui["Val$Id"].Text = $Value
    $s = $ui["Sub$Id"]
    if ($Sub) { $s.Text = $Sub; $s.Visibility = 'Visible' } else { $s.Text = ''; $s.Visibility = 'Collapsed' }
}

function Format-GB([double]$MB) { ($MB / 1024).ToString('0.#', [Globalization.CultureInfo]::InvariantCulture) + ' GB' }

function Open-Path([string]$Path) {
    try { Start-Process -FilePath $Path | Out-Null; return $true }
    catch {
        # A .md file with no program for it: Notepad.
        try { Start-Process -FilePath 'notepad.exe' -ArgumentList "`"$Path`"" | Out-Null; return $true } catch { Set-Status "Could not open $Path"; return $false }
    }
}
function Open-Guide {
    $how = Join-Path $repo 'HOW-TO-RUN.md'
    if (-not (Test-Path -LiteralPath $how)) { $how = Join-Path $repo 'docs\setup-and-quickstart.md' }
    if (-not (Test-Path -LiteralPath $how)) { $how = Join-Path $repo 'README.md' }
    if (Open-Path $how) { Set-Status "Opened $([IO.Path]::GetFileName($how))." }
}
function Open-Kbm {
    $k = Join-Path $repo 'kbm.md'
    if (-not (Test-Path -LiteralPath $k)) { $k = Join-Path $repo 'docs\controls-and-input.md' }
    if (Test-Path -LiteralPath $k) { if (Open-Path $k) { Set-Status "Opened $([IO.Path]::GetFileName($k)) (keyboard and mouse)." } } else { Set-Status 'Keyboard and mouse guide is not in this folder.' }
}
function Open-Logs {
    $logs = if (Get-Command Get-XiaohuLogsDir -ErrorAction SilentlyContinue) { Get-XiaohuLogsDir } else { Join-Path $env:LOCALAPPDATA 'victory\logs' }
    if (-not (Test-Path -LiteralPath $logs)) { Set-Status 'No logs yet: the game writes them in %LOCALAPPDATA%\victory\logs at its first start.'; $logs = Split-Path $logs -Parent }
    if ($logs -and (Test-Path -LiteralPath $logs)) { Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$logs`"" | Out-Null }
}

# ---- Pages and layout -------------------------------------------------------------------------------------------

function Show-Page([string]$Name) {
    foreach ($p in 'PagePlay', 'PageSystem', 'PageSaves', 'PageMods', 'PageController', 'PageSettings', 'PageReport', 'PageHelp') {
        if ($ui[$p]) { $ui[$p].Visibility = if ($p -eq "Page$Name") { 'Visible' } else { 'Collapsed' } }
    }
    if ($Name -eq 'Settings') { Update-SettingsUi -IfChanged }
    elseif ($Name -eq 'Controller') { Update-SettingsUi -IfChanged; Show-PadPage }
    elseif ($Name -eq 'Saves') { Update-SavesUi }
    elseif ($Name -eq 'Mods') { Update-ModsUi }
}

# ---- Mods page --------------------------------------------------------------------------------------------------

$script:ModsSyncing = $false

function Get-ActiveModsContext {
    if ($Snapshot -and $SnapshotModsRoot) {
        $fakeLocal = Join-Path $SnapshotModsRoot 'localappdata'
        $fakeExe = Join-Path $SnapshotModsRoot 'target\release\victory.exe'
        $logPath = if ($SnapshotLog -and $SnapshotLog -ine 'none') { $SnapshotLog } else { '' }
        return @{
            TargetModsDir = (Join-Path $SnapshotModsRoot 'mods')
            SearchFolders = (Get-ModSearchFolders -RepoRoot $SnapshotModsRoot -ExePath $fakeExe -LocalAppData $fakeLocal)
            LogPath       = $logPath
        }
    }
    $exe = Resolve-VictoryBinary
    $localApp = if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { '' }
    $logPath = if ($Snapshot -and $SnapshotLog -ieq 'none') { '' }
        elseif ($Snapshot -and $SnapshotLog) { $SnapshotLog }
        else { Find-LatestRunLog -LocalAppData $localApp -CheckEnvLog }
    return @{
        TargetModsDir = (Join-Path $repo 'mods')
        SearchFolders = (Get-ModSearchFolders -RepoRoot $repo -ExePath $exe -LocalAppData $localApp)
        LogPath       = $logPath
    }
}

function Set-ModsActionMessage([string]$Text, [string]$Tone = 'muted') {
    if (-not $Text) {
        $ui.ModsActionStatus.Text = ''
        $ui.ModsActionStatus.Visibility = 'Collapsed'
        return
    }
    $ui.ModsActionStatus.Text = $Text
    $ui.ModsActionStatus.Foreground = if ($Brush.ContainsKey($Tone)) { $Brush[$Tone] } else { $Brush.muted }
    $ui.ModsActionStatus.Visibility = 'Visible'
}

function New-ModRowControl($Entry) {
    $grid = New-Object Windows.Controls.Grid
    $grid.Margin = New-Object Windows.Thickness(0, 7, 0, 7)
    $col0 = New-Object Windows.Controls.ColumnDefinition
    $col0.Width = New-Object Windows.GridLength(1, [Windows.GridUnitType]::Star)
    $col1 = New-Object Windows.Controls.ColumnDefinition
    $col1.Width = [Windows.GridLength]::Auto
    [void]$grid.ColumnDefinitions.Add($col0)
    [void]$grid.ColumnDefinitions.Add($col1)

    $left = New-Object Windows.Controls.StackPanel
    $left.Margin = New-Object Windows.Thickness(0, 0, 14, 0)
    $left.VerticalAlignment = 'Center'

    $top = New-Object Windows.Controls.WrapPanel
    $top.VerticalAlignment = 'Center'
    $nameTb = New-Object Windows.Controls.TextBlock
    $nameTb.Text = [string]$Entry.FileName
    $nameTb.FontWeight = 'SemiBold'
    $nameTb.FontSize = 14
    $nameTb.Foreground = if ($Entry.State -eq 'off') { $Brush.muted } else { $Brush.text }
    $nameTb.TextWrapping = 'Wrap'
    $nameTb.Margin = New-Object Windows.Thickness(0, 0, 8, 0)
    $nameTb.VerticalAlignment = 'Center'
    $nameTb.ToolTip = [string]$Entry.FullPath
    [void]$top.Children.Add($nameTb)

    $pill = New-Object Windows.Controls.Border
    $pillStyle = if ($Entry.State -eq 'on') { 'PillOk' } elseif ($Entry.State -eq 'shadowed') { 'PillWarn' } else { 'Pill' }
    $pill.Style = $ui.RootBorder.FindResource($pillStyle)
    $pill.Margin = New-Object Windows.Thickness(0, 2, 0, 2)
    $pill.VerticalAlignment = 'Center'
    $pillText = New-Object Windows.Controls.TextBlock
    $pillText.Style = $ui.RootBorder.FindResource('PillText')
    $pillText.Text = if ($Entry.State -eq 'on') { 'ON' } elseif ($Entry.State -eq 'shadowed') { 'SHADOWED' } else { 'OFF' }
    $pill.Child = $pillText
    [void]$top.Children.Add($pill)
    [void]$left.Children.Add($top)

    $meta = New-Object Windows.Controls.TextBlock
    $meta.Style = $ui.RootBorder.FindResource('Muted')
    $meta.FontSize = 12.5
    $meta.Margin = New-Object Windows.Thickness(0, 3, 0, 0)
    $meta.Text = "$($Entry.FolderLabel)  |  $($Entry.SizeText)  |  $($Entry.DateText)"
    $meta.ToolTip = [string]$Entry.FullPath
    [void]$left.Children.Add($meta)

    if ($Entry.State -eq 'shadowed' -and $Entry.ShadowedBy) {
        $sh = New-Object Windows.Controls.TextBlock
        $sh.FontSize = 12
        $sh.Foreground = $Brush.warn
        $sh.TextWrapping = 'Wrap'
        $sh.Margin = New-Object Windows.Thickness(0, 2, 0, 0)
        $sh.Text = "Shadowed by a same-named file in $($Entry.ShadowedBy) (this copy will not load)."
        [void]$left.Children.Add($sh)
    }

    [Windows.Controls.Grid]::SetColumn($left, 0)
    [void]$grid.Children.Add($left)

    $actions = New-Object Windows.Controls.StackPanel
    $actions.Orientation = 'Horizontal'
    $actions.VerticalAlignment = 'Center'

    $togBtn = New-Object Windows.Controls.Button
    $togBtn.Style = $ui.RootBorder.FindResource('Btn')
    $togBtn.Content = if ($Entry.State -eq 'off') { 'Switch on' } else { 'Switch off' }
    $togBtn.MinWidth = 94
    $togBtn.Padding = New-Object Windows.Thickness(12, 5, 12, 5)
    $togBtn.Tag = $Entry
    $togBtn.ToolTip = if ($Entry.State -eq 'off') { 'Rename back to active .dll/.asi so the loader picks it up' } else { 'Rename to .off so the loader skips it' }
    $togBtn.Add_Click({
            param($s, $e)
            $it = $s.Tag
            if (-not $it) { return }
            $enable = ($it.State -eq 'off')
            $res = Set-ModFileEnabled $it.FullPath $enable
            if ($res.Ok) {
                $verb = if ($enable) { 'Switched on' } else { 'Switched off' }
                $leafNew = [IO.Path]::GetFileName($res.NewPath)
                Set-ModsActionMessage "$verb $($it.FileName) (now $leafNew)." 'ok'
                Set-Status "$verb $($it.FileName)."
            } else {
                Set-ModsActionMessage $res.Error 'bad'
                Set-Status $res.Error
            }
            Update-ModsUi
        })
    [void]$actions.Children.Add($togBtn)

    $remBtn = New-Object Windows.Controls.Button
    $remBtn.Style = $ui.RootBorder.FindResource('DangerBtn')
    $remBtn.Content = 'Remove'
    $remBtn.Padding = New-Object Windows.Thickness(12, 5, 12, 5)
    $remBtn.Margin = New-Object Windows.Thickness(8, 0, 0, 0)
    $remBtn.Tag = $Entry
    $remBtn.ToolTip = 'Move this file to mods\removed-(date) (never deletes)'
    $remBtn.Add_Click({
            param($s, $e)
            $it = $s.Tag
            if (-not $it) { return }
            $res = Remove-ModFile $it.FullPath
            if ($res.Ok) {
                $dirLeaf = [IO.Path]::GetFileName($res.RemovedDir)
                Set-ModsActionMessage "Moved $($it.FileName) to $dirLeaf\ (kept safely, not deleted)." 'ok'
                Set-Status "Moved $($it.FileName) to $dirLeaf\."
            } else {
                Set-ModsActionMessage $res.Error 'bad'
                Set-Status $res.Error
            }
            Update-ModsUi
        })
    [void]$actions.Children.Add($remBtn)

    [Windows.Controls.Grid]::SetColumn($actions, 1)
    [void]$grid.Children.Add($actions)
    return $grid
}

function Update-ModsUi {
    $ctx = Get-ActiveModsContext
    $ui.ModsPathText.Text = $ctx.TargetModsDir

    $modsEnabled = Get-LoadModsEnabled (Get-SettingsPath)
    $script:ModsSyncing = $true
    try {
        $ui.ModsLoadToggle.IsChecked = $modsEnabled
        $ui.ModsLoadToggle.Content = if ($modsEnabled) { 'On' } else { 'Off' }
    } finally {
        $script:ModsSyncing = $false
    }
    $ui.ModsDisabledBanner.Visibility = if ($modsEnabled) { 'Collapsed' } else { 'Visible' }

    # Last-run load failures banner
    $ui.ModsFailHost.Children.Clear()
    $failInfo = Read-ModFailuresFromLog $ctx.LogPath
    if ($failInfo.Failures -and $failInfo.Failures.Count -gt 0) {
        $ui.ModsFailTitle.Text = "Last run ($($failInfo.LogName)): $($failInfo.Failures.Count) mod(s) failed to load"
        $words = @{}
        if (@($failInfo.Failures | Where-Object { $_.ErrorCode -in 225, 226 }).Count) {
            try { $words = (Read-LocaleCatalog $repo (Get-DesiredLocaleTag (Read-SettingsFile (Get-SettingsPath)))).Messages } catch { }
        }
        foreach ($f in $failInfo.Failures) {
            $why = if ($f.ErrorCode -in 225, 226) { Format-ModLoadError $f.ErrorCode $words } else { $f.Explanation }
            $tb = New-Object Windows.Controls.TextBlock
            $tb.TextWrapping = 'Wrap'
            $tb.Foreground = $Brush.warnText
            $tb.FontSize = 13
            $tb.Margin = New-Object Windows.Thickness(0, 2, 0, 2)
            $tb.Text = "$($f.FileName) -- $why"
            [void]$ui.ModsFailHost.Children.Add($tb)
        }
        $ui.ModsFailBox.Visibility = 'Visible'
    } else {
        $ui.ModsFailBox.Visibility = 'Collapsed'
    }

    # Installed mods list across all search folders
    $ui.ModsListHost.Children.Clear()
    $entries = @(Get-ModEntries $ctx.SearchFolders)
    if ($entries.Count -eq 0) {
        $ui.ModsCountText.Text = '0 mods'
        $ui.ModsEmptyText.Visibility = 'Visible'
        return
    }
    $ui.ModsEmptyText.Visibility = 'Collapsed'
    $onCount = @($entries | Where-Object { $_.State -eq 'on' }).Count
    $offCount = @($entries | Where-Object { $_.State -eq 'off' }).Count
    $shCount = @($entries | Where-Object { $_.State -eq 'shadowed' }).Count
    $parts = @()
    if ($onCount -gt 0) { $parts += "$onCount on" }
    if ($offCount -gt 0) { $parts += "$offCount off" }
    if ($shCount -gt 0) { $parts += "$shCount shadowed" }
    $detail = if ($parts.Count) { " ($($parts -join ', '))" } else { '' }
    $ui.ModsCountText.Text = "$($entries.Count) mod$(if ($entries.Count -ne 1) { 's' })$detail"

    $first = $true
    foreach ($entry in $entries) {
        if (-not $first) {
            $sep = New-Object Windows.Controls.Border
            $sep.Height = 1
            $sep.Background = $Brush.cardBd
            $sep.Margin = New-Object Windows.Thickness(0, 2, 0, 2)
            [void]$ui.ModsListHost.Children.Add($sep)
        }
        $first = $false
        [void]$ui.ModsListHost.Children.Add((New-ModRowControl $entry))
    }
}

function Get-SavePaths {
    # The folder a start hands to the game, the same the backup before a start copies (launch-checks.ps1).
    $dataDir = ''
    $trouble = ''
    try {
        $said = Read-VictorySettingsMap (Get-SettingsPath)
        $dataDir = Get-GameDataDir $said $repo
        $trouble = Get-FolderTrouble $said $repo
    } catch { }
    $titleDir = if ($dataDir) { Join-Path $dataDir '7952987A' } else { '' }
    return @{
        DataDir    = $dataDir
        Trouble    = $trouble
        TitleDir   = $titleDir
        SavesDir   = if ($titleDir) { Join-Path $titleDir 'saves' } else { '' }
        BackupsDir = if ($titleDir) { Join-Path $titleDir 'save-backups' } else { '' }
    }
}

function Resolve-VictoryBinary {
    if ($SnapshotExe -and (Test-Path -LiteralPath $SnapshotExe -PathType Leaf)) {
        return (Resolve-Path -LiteralPath $SnapshotExe).Path
    }
    if ($env:VICTORY_EXE -and (Test-Path -LiteralPath $env:VICTORY_EXE -PathType Leaf)) {
        return (Resolve-Path -LiteralPath $env:VICTORY_EXE).Path
    }
    if ($script:Readings -and $script:Readings.BuiltFullPath -and (Test-Path -LiteralPath $script:Readings.BuiltFullPath -PathType Leaf)) {
        return [string]$script:Readings.BuiltFullPath
    }
    foreach ($rel in @('target\release\victory.exe', 'target\release\xiaohu.exe', 'bin\victory.exe', 'bin\xiaohu.exe', 'target\debug\victory.exe')) {
        $cand = Join-Path $repo $rel
        if (Test-Path -LiteralPath $cand -PathType Leaf) { return $cand }
    }
    return ''
}

function Update-SavesUi {
    $p = Get-SavePaths
    $ui.SavesPathText.Text = if ($p.SavesDir) { $p.SavesDir } else { '(unavailable)' }
    $ui.BackupsPathText.Text = if ($p.BackupsDir) { $p.BackupsDir } else { '(unavailable)' }
    if ($p.Trouble) { $ui.SavesInfoText.Text = $p.Trouble; return }
    foreach ($n in 'SavesDir', 'BackupsDir') { $p[$n] = ConvertTo-LongPath $p[$n] }
    $containers = 0
    if ($p.SavesDir -and (Test-Path -LiteralPath $p.SavesDir -PathType Container)) {
        try {
            $scidDir = "$($p.SavesDir)\0009000000000001\00000000-0000-0000-0000-00007952987a"
            if (Test-Path -LiteralPath $scidDir -PathType Container) {
                $containers = @(Get-ChildItem -LiteralPath $scidDir -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -like '*~*' -and $_.Name -notlike 'SettingsProfileSettings*' }).Count
            }
        } catch { }
    }
    $backups = 0
    if ($p.BackupsDir -and (Test-Path -LiteralPath $p.BackupsDir -PathType Container)) {
        try {
            $zipBackups = @(Get-ChildItem -LiteralPath $p.BackupsDir -File -Filter '*.zip' -ErrorAction SilentlyContinue).Count
            $autoBackups = @(Get-ChildItem -LiteralPath $p.BackupsDir -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '^(?:saves|zero-id-recovery)-\d{8}-\d{6}(-[1-9]\d*)?$' }).Count
            $backups = $zipBackups + $autoBackups
        } catch { }
    }
    $saveNote = if ($containers -gt 0) { "$containers save container(s) found" } elseif ($p.SavesDir -and (Test-Path -LiteralPath $p.SavesDir -PathType Container)) { 'Save folder exists (no containers yet)' } else { 'No saves yet (created at first launch or import)' }
    $bakNote = if ($backups -gt 0) { "$backups backup(s) in save-backups" } else { 'no backups yet' }
    $ui.SavesInfoText.Text = "$saveNote; $bakNote."
}

function Start-SdkTool([string]$CmdFile, [string]$Label, [string]$ButtonName) {
    $cmd = Join-Path $repo $CmdFile
    if (-not (Test-Path -LiteralPath $cmd -PathType Leaf)) {
        Set-Status "$CmdFile is not in this folder."
        return
    }
    if ($ButtonName -and $ui.ContainsKey($ButtonName)) { $ui[$ButtonName].IsEnabled = $false }
    Set-Status "Started $CmdFile in a console window. This PC will refresh when it finishes."
    Start-Background $RunSdkCmd @($cmd, $repo, $Label, $ButtonName) {
        param($res, $err)
        $btnName = if ($res -and $res.ButtonName) { [string]$res.ButtonName } else { '' }
        $lbl = if ($res -and $res.Label) { [string]$res.Label } else { 'SDK' }
        if ($btnName -and $ui.ContainsKey($btnName)) { $ui[$btnName].IsEnabled = $true }
        else { foreach ($k in 'DlssGet', 'FsrGet', 'D3d12Get', 'VfgGet') { if ($ui.ContainsKey($k)) { $ui[$k].IsEnabled = $true } } }
        if ($err) {
            Set-Status "$lbl installer error: $err"
        } elseif ($res -and $res.Ok) {
            Set-Status "$lbl helper finished. Refreshing This PC..."
        } else {
            $code = if ($res) { $res.Code } else { -1 }
            Set-Status "$lbl helper closed (exit code $code). Refreshing This PC..."
        }
        Start-Readings
    }
}

function Start-SaveImport([string]$ChosenPath) {
    if (-not $ChosenPath) { return }
    if (@(Get-GameProcesses).Count) {
        $msg = 'Close the running game before importing saves.'
        $ui.SavesStatus.Text = $msg
        $ui.SavesStatus.Foreground = $Brush.warn
        Set-Status $msg
        return
    }
    # The program by itself would put them into another folder than the one named.
    $into = Get-SavePaths
    if ($into.Trouble -or -not $into.DataDir) {
        $msg = "Nothing was imported. $(if ($into.Trouble) { $into.Trouble } else { 'The folder of the saves could not be made out.' })"
        $ui.SavesStatus.Text = $msg
        $ui.SavesStatus.Foreground = $Brush.warn
        Set-Status $msg
        return
    }
    $exe = Resolve-VictoryBinary
    if (-not $exe) {
        $msg = Get-NoEngineText "$($script:XiaohuBrand) engine (victory.exe) is not built yet. Build it first, then try importing again."
        $ui.SavesStatus.Text = $msg
        $ui.SavesStatus.Foreground = $Brush.warn
        Set-Status $msg
        return
    }
    $ui.SavesImportFolderBtn.IsEnabled = $false
    $ui.SavesImportZipBtn.IsEnabled = $false
    $ui.SavesStatus.Text = "Importing save from $ChosenPath..."
    $ui.SavesStatus.Foreground = $Brush.accent
    $ui.SavesOutput.Text = ''
    Set-Status 'Running victory.exe import-save...'
    $gameDir = if ($script:Readings -and $script:Readings.GameDir) { [string]$script:Readings.GameDir } else { '' }
    Start-Background $RunImportSave @($exe, $ChosenPath, $repo, $gameDir, [string]$into.DataDir) {
        param($res, $err)
        $ui.SavesImportFolderBtn.IsEnabled = $true
        $ui.SavesImportZipBtn.IsEnabled = $true
        $outText = if ($res -and $res.Output) { [string]$res.Output } elseif ($err) { [string]$err } else { '' }
        $ui.SavesOutput.Text = $outText
        if ($res -and $res.Ok) {
            $ui.SavesStatus.Text = 'Save imported successfully. Existing saves were backed up and game settings were preserved.'
            $ui.SavesStatus.Foreground = $Brush.ok
            Set-Status 'Save imported successfully.'
        } else {
            $firstLine = @($outText -split '\r?\n' | ForEach-Object { $_.Trim() } | Where-Object { $_ } | Select-Object -First 1) -join ''
            $why = if ($firstLine) { $firstLine } elseif ($err) { $err } else { 'Import failed' }
            $ui.SavesStatus.Text = "Save import failed: $why"
            $ui.SavesStatus.Foreground = $Brush.bad
            Set-Status "Save import failed: $why"
        }
        Update-SavesUi
    }
}

# Side by side when there is room, one above the other when not (large text scaling, a small screen).
function Update-Layout([double]$Width = 0) {
    if ($Width -le 0) { $Width = $ui.Pages.ActualWidth }
    if ($Width -le 0) { return }
    $star = New-Object Windows.GridLength(1, [Windows.GridUnitType]::Star)
    $zero = New-Object Windows.GridLength(0)
    $auto = [Windows.GridLength]::Auto
    # Play page: Status at a glance strip (4 cols -> 2 cols), inline Render Scale header, ModeGrid (2 cols -> 1 col).
    if ($ui.StatusStripGrid) {
        $ui.StatusStripGrid.Columns = if ($Width -lt 760) { 2 } else { 4 }
    }
    if ($ui.ModeHdrCol0 -and $ui.ModeHdrCol1 -and $ui.RenderScaleBox) {
        if ($Width -lt 780) {
            $ui.ModeHdrCol0.Width = $star; $ui.ModeHdrCol1.Width = $zero
            [Windows.Controls.Grid]::SetColumn($ui.RenderScaleBox, 0); [Windows.Controls.Grid]::SetRow($ui.RenderScaleBox, 1)
            $ui.RenderScaleBox.Margin = New-Object Windows.Thickness(0, 10, 0, 0)
            $ui.RenderScaleBox.HorizontalAlignment = 'Left'
        } else {
            $ui.ModeHdrCol0.Width = $star; $ui.ModeHdrCol1.Width = $auto
            [Windows.Controls.Grid]::SetColumn($ui.RenderScaleBox, 1); [Windows.Controls.Grid]::SetRow($ui.RenderScaleBox, 0)
            $ui.RenderScaleBox.Margin = New-Object Windows.Thickness(0)
            $ui.RenderScaleBox.HorizontalAlignment = 'Right'
        }
    }
    $ui.ModeGrid.Columns = if ($Width -lt 640) { 1 } else { 2 }
    if ($ui.ScaleGrid) { $ui.ScaleGrid.Columns = 2 }
    $script:CompactPlayBar = $Width -lt 740
    $ui.PlayNote.Visibility = if ($script:CompactPlayBar) { 'Collapsed' } else { 'Visible' }
    if ($ui.PlayPrepareBtn) { $ui.PlayPrepareBtn.Visibility = if ($Width -lt 760) { 'Collapsed' } else { 'Visible' } }
    if ($ui.PlayReportQuickBtn) { $ui.PlayReportQuickBtn.Visibility = if ($Width -lt 600) { 'Collapsed' } else { 'Visible' } }
    if (Get-Command Update-ModeVisuals -ErrorAction SilentlyContinue) { Update-ModeVisuals }

    # This PC secondary page: 2 columns when wide, stacked when narrow.
    if ($ui.SysPageCol0 -and $ui.SysPageCol1 -and $ui.SysSideColumn -and $ui.SysColumn) {
        if ($Width -lt 840) {
            $ui.SysPageCol0.Width = $star; $ui.SysPageCol1.Width = $zero
            [Windows.Controls.Grid]::SetColumn($ui.SysSideColumn, 0); [Windows.Controls.Grid]::SetRow($ui.SysSideColumn, 1)
            $ui.SysColumn.Margin = New-Object Windows.Thickness(0, 0, 0, 16)
        } else {
            $ui.SysPageCol0.Width = New-Object Windows.GridLength(1.15, [Windows.GridUnitType]::Star)
            $ui.SysPageCol1.Width = $star
            [Windows.Controls.Grid]::SetColumn($ui.SysSideColumn, 1); [Windows.Controls.Grid]::SetRow($ui.SysSideColumn, 0)
            $ui.SysColumn.Margin = New-Object Windows.Thickness(0, 0, 20, 0)
        }
    }
    if ($Width -lt 900) {
        $ui.SetCol0.Width = $star; $ui.SetCol1.Width = $zero
        [Windows.Controls.Grid]::SetColumn($ui.SetRight, 0); [Windows.Controls.Grid]::SetRow($ui.SetRight, 1)
        $ui.SetLeft.Margin = New-Object Windows.Thickness(0, 0, 0, 14)
    } else {
        $ui.SetCol0.Width = $star; $ui.SetCol1.Width = New-Object Windows.GridLength(380)
        [Windows.Controls.Grid]::SetColumn($ui.SetRight, 1); [Windows.Controls.Grid]::SetRow($ui.SetRight, 0)
        $ui.SetLeft.Margin = New-Object Windows.Thickness(0, 0, 16, 0)
    }
}

# ---- Status at a glance strip & Automatic Update UI -------------------------------------------------------------

$script:LastRunSummary = $null
$script:UpdateState = $null
$script:UpdateBusy = $false
$script:UpdateSync = $null
$script:UpdateProgressTimer = $null

function Format-ShortGpuName([string]$Raw) {
    if (-not $Raw) { return 'Not read' }
    $s = $Raw.Trim()
    $s = $s -replace '^NVIDIA GeForce\s+', ''
    $s = $s -replace '^AMD Radeon\(TM\)\s+', 'Radeon '
    $s = $s -replace '^AMD Radeon\s+', 'Radeon '
    $s = $s -replace '^Intel\(R\)\s+Arc\(TM\)\s+', 'Arc '
    return $s
}

function Update-GlanceStrip {
    # 1. Card + Driver
    if ($ui.GlanceGpuVal) {
        $r = $script:Readings
        if ($null -eq $r) {
            $ui.GlanceGpuDot.Fill = $Brush.none
            $ui.GlanceGpuVal.Text = 'Reading...'
            $ui.GlanceGpuSub.Text = 'Checking GPU and driver...'
        } else {
            $drvText = ''
            if ($r.DriverVersion) {
                if (Get-Command ConvertTo-NvidiaDriverVersion -ErrorAction SilentlyContinue) {
                    $parsed = ConvertTo-NvidiaDriverVersion ([string]$r.DriverVersion)
                    if ($parsed -and $parsed.Text) { $drvText = $parsed.Text }
                }
                if (-not $drvText) { $drvText = [string]$r.DriverVersion }
            }
            $shortGpu = Format-ShortGpuName ([string]$r.GpuName)
            $subParts = @()
            if ($drvText) { $subParts += "Driver $drvText" }
            if ($r.CardMB -gt 0) { $subParts += (Format-GB $r.CardMB) }
            $gpuTone = 'ok'
            if (-not $r.GpuName) { $gpuTone = 'none' }
            elseif (($r.DriverAdvice -and $r.DriverAdvice.Kind -eq 'ask') -or ($r.NvHeap -and $r.NvHeap.NeedsFix) -or ($r.CardMB -gt 0 -and $r.CardMB -lt [int64]$r.Card8BelowMB)) { $gpuTone = 'warn' }
            $ui.GlanceGpuDot.Fill = $Brush[$gpuTone]
            $ui.GlanceGpuVal.Text = $shortGpu
            $ui.GlanceGpuSub.Text = if ($subParts.Count) { $subParts -join '  |  ' } else { 'Open This PC for details' }
        }
    }

    # 2. Shader Cache
    if ($ui.GlanceShaderVal) {
        $s = $script:ShaderStatus
        if ($null -eq $s) {
            $ui.GlanceShaderDot.Fill = $Brush.none
            $ui.GlanceShaderVal.Text = 'Unavailable'
            $ui.GlanceShaderSub.Text = Get-NoEngineText 'Engine not built yet' -Short
        } else {
            $st = [string]$s.State
            switch ($st) {
                'UpToDate' {
                    $ui.GlanceShaderDot.Fill = $Brush.ok
                    $ui.GlanceShaderVal.Text = 'Ready'
                    $ui.GlanceShaderSub.Text = 'Up to date for this build'
                }
                'Changed' {
                    $ui.GlanceShaderDot.Fill = $Brush.warn
                    $ui.GlanceShaderVal.Text = 'To rebuild'
                    $ui.GlanceShaderSub.Text = 'Settings or build changed'
                }
                'NotPreloaded' {
                    $ui.GlanceShaderDot.Fill = $Brush.accent
                    $ui.GlanceShaderVal.Text = if ($s.LegacyWarm) { 'Warm cache' } else { 'To build' }
                    $ui.GlanceShaderSub.Text = if ($s.LegacyWarm) { 'Legacy cache found' } else { 'Preload or build on Play' }
                }
                default {
                    $ui.GlanceShaderDot.Fill = $Brush.none
                    $ui.GlanceShaderVal.Text = 'Unavailable'
                    $ui.GlanceShaderSub.Text = 'Open This PC to check'
                }
            }
        }
    }

    # 3. RAM Mode
    if ($ui.GlanceRamVal) {
        $r = $script:Readings
        $is16 = ($script:Mode -eq '16')
        $ramText = if ($r -and $r.RamMB -gt 0) { Format-GB $r.RamMB } else { '' }
        if ($is16) {
            $ui.GlanceRamDot.Fill = $Brush.accent
            $ui.GlanceRamVal.Text = '16 GB RAM mode'
            $ui.GlanceRamSub.Text = if ($ramText) { "$ramText RAM  |  Lower caps" } else { 'PLAY_16GB.cmd active' }
        } else {
            $rec16 = ($script:Recommended -eq '16')
            $ui.GlanceRamDot.Fill = if ($rec16) { $Brush.warn } elseif ($r -and $r.RamMB -gt 0) { $Brush.ok } else { $Brush.none }
            $ui.GlanceRamVal.Text = if ($ramText) { "Standard ($ramText)" } else { 'Standard' }
            $ui.GlanceRamSub.Text = if ($rec16) { '16 GB profile recommended' } else { "Mode $($script:Mode) active" }
        }
    }

    # 4. Last Run FPS
    if ($ui.GlanceFpsVal) {
        $lr = $script:LastRunSummary
        if ($null -eq $lr -or -not $lr.HasRun) {
            $ui.GlanceFpsDot.Fill = $Brush.none
            $ui.GlanceFpsVal.Text = 'No runs yet'
            $ui.GlanceFpsSub.Text = 'Click to open Report'
        } else {
            $fpsTone = if ($lr.Kind -eq 'crash') { 'bad' } elseif ($lr.Kind -eq 'ok') { 'ok' } else { 'none' }
            $ui.GlanceFpsDot.Fill = $Brush[$fpsTone]
            $ui.GlanceFpsVal.Text = if ($lr.FpsText) { [string]$lr.FpsText } elseif ($lr.Kind -eq 'crash') { 'Crashed' } else { 'Finished' }
            $ui.GlanceFpsSub.Text = if ($lr.Kind -eq 'crash') { 'Last run crashed  |  Report' } elseif ($lr.Kind -eq 'ok') { 'Last run ended cleanly' } else { 'Open Report for details' }
        }
    }

    # Readiness badge on Play page + attention dot on This PC nav tab.
    if ($ui.PlayPcBadgeText -and $ui.PlayPcBadgeDot) {
        $r = $script:Readings
        if ($null -eq $r) {
            $ui.PlayPcBadgeDot.Fill = $Brush.none
            $ui.PlayPcBadgeText.Text = 'Reading PC...'
            if ($ui.NavSystemDot) { $ui.NavSystemDot.Visibility = 'Collapsed' }
        } else {
            $issues = 0
            if (-not $r.GameDir) { $issues++ }
            if ($r.Hags -eq 'off' -and $r.NeedsHags -and (Test-ModeFrameGen $script:Mode)) { $issues++ }
            if ($r.Avx2 -eq 'no') { $issues++ }
            if (-not $r.D3d12) { $issues++ }
            if ($r.NvHeap -and $r.NvHeap.NeedsFix) { $issues++ }
            if ((-not $r.NoDlss) -and (-not $r.Dlss)) { $issues++ }
            if (($r.NeedsFsr -or $r.NoDlss) -and (-not $r.Fsr)) { $issues++ }
            if ($issues -gt 0) {
                $ui.PlayPcBadgeDot.Fill = $Brush.warn
                $ui.PlayPcBadgeText.Text = if ($issues -eq 1) { 'This PC: 1 item' } else { "This PC: $issues items" }
                if ($ui.NavSystemDot) { $ui.NavSystemDot.Visibility = 'Visible' }
            } else {
                $ui.PlayPcBadgeDot.Fill = $Brush.ok
                $ui.PlayPcBadgeText.Text = 'This PC: Ready'
                if ($ui.NavSystemDot) { $ui.NavSystemDot.Visibility = 'Collapsed' }
            }
        }
    }
    if ($ui.PlayRecPillBtn) {
        $showRec = [bool]($script:Recommended -and $script:Mode -ne $script:Recommended)
        $ui.PlayRecPillBtn.Visibility = if ($showRec) { 'Visible' } else { 'Collapsed' }
    }
}

function Hide-UpdateBanner {
    if ($ui.UpdateBanner) { $ui.UpdateBanner.Visibility = 'Collapsed' }
    if ($ui.UpdateProgressBar) { $ui.UpdateProgressBar.Visibility = 'Collapsed'; $ui.UpdateProgressBar.Value = 0 }
}

function Show-UpdateBanner {
    param(
        [Parameter(Mandatory)][string]$Kind,
        [string]$Title = '',
        [string]$Sub = '',
        [int]$Progress = -1,
        [hashtable]$UpdateInfo = $null
    )
    if (-not $ui.UpdateBanner) { return }
    if ($null -ne $UpdateInfo) { $script:UpdateState = $UpdateInfo }
    $ui.UpdateBannerTitle.Text = $Title
    if ($Sub) {
        $ui.UpdateBannerSub.Text = $Sub
        $ui.UpdateBannerSub.Visibility = 'Visible'
    } else {
        $ui.UpdateBannerSub.Text = ''
        $ui.UpdateBannerSub.Visibility = 'Collapsed'
    }
    if ($Progress -ge 0) {
        $ui.UpdateProgressBar.Value = [Math]::Max(0, [Math]::Min(100, $Progress))
        $ui.UpdateProgressBar.Visibility = 'Visible'
    } else {
        $ui.UpdateProgressBar.Visibility = 'Collapsed'
    }
    switch ($Kind) {
        'available' {
            $ui.UpdateBanner.Background = $Brush.infoBg
            $ui.UpdateBanner.BorderBrush = $Brush.infoBd
            $ui.UpdateBannerTitle.Foreground = $Brush.accent
            $ui.UpdateNowBtn.Visibility = 'Visible'
            $ui.UpdateNowBtn.IsEnabled = [bool]($script:UpdateState -and $script:UpdateState.HasAssets)
            $ui.UpdateNowBtn.Content = 'Update now'
            $ui.UpdateNotesBtn.Visibility = 'Visible'
            $ui.UpdateLaterBtn.Visibility = 'Visible'
            $ui.UpdateLaterBtn.Content = 'Later'
            $ui.UpdateLaterBtn.IsEnabled = $true
        }
        'progress' {
            $ui.UpdateBanner.Background = $Brush.infoBg
            $ui.UpdateBanner.BorderBrush = $Brush.infoBd
            $ui.UpdateBannerTitle.Foreground = $Brush.text
            $ui.UpdateNowBtn.Visibility = 'Visible'
            $ui.UpdateNowBtn.IsEnabled = $false
            $ui.UpdateNowBtn.Content = 'Updating...'
            $ui.UpdateNotesBtn.Visibility = 'Collapsed'
            $ui.UpdateLaterBtn.Visibility = 'Collapsed'
        }
        'error' {
            $ui.UpdateBanner.Background = $Brush.warnBg
            $ui.UpdateBanner.BorderBrush = $Brush.warnBd
            $ui.UpdateBannerTitle.Foreground = $Brush.warnText
            $ui.UpdateNowBtn.Visibility = if ($script:UpdateState -and $script:UpdateState.HasAssets) { 'Visible' } else { 'Collapsed' }
            $ui.UpdateNowBtn.IsEnabled = $true
            $ui.UpdateNowBtn.Content = 'Try again'
            $ui.UpdateNotesBtn.Visibility = 'Visible'
            $ui.UpdateLaterBtn.Visibility = 'Visible'
            $ui.UpdateLaterBtn.Content = 'Dismiss'
            $ui.UpdateLaterBtn.IsEnabled = $true
        }
    }
    $ui.UpdateBanner.Visibility = 'Visible'
}

function Start-UpdateCheck([switch]$Manual) {
    if ($script:UpdateBusy) {
        if ($Manual) { Set-Status 'An update check or install is already in progress.' }
        return
    }
    if ($script:ReadOnlyMode -or $Snapshot -or $SelfTest) { return }
    $localVer = if ($script:XiaohuVersion) { $script:XiaohuVersion } else { '' }
    if (-not $localVer) {
        if ($Manual) {
            Show-UpdateBanner -Kind 'error' -Title 'Cannot check for updates' -Sub 'Local VERSION file was not found in this folder.'
        }
        return
    }
    if (-not $Manual) {
        $ini = Read-LauncherIni $script:SettingsDir
        if (-not (Test-ShouldAutoCheckUpdate $ini ([DateTime]::UtcNow)) -and -not (Test-UpdateUnfinished $repo)) { return }
    }
    $script:UpdateBusy = $true
    if ($ui.UpdateCheckBtn) { $ui.UpdateCheckBtn.IsEnabled = $false }
    if ($Manual) {
        Set-Status 'Checking GitHub Releases for updates...'
        if ($ui.UpdateHintText) { $ui.UpdateHintText.Text = 'Checking...'; $ui.UpdateHintText.Visibility = 'Visible' }
    }
    $fnList = @('ConvertTo-UpdateSemVer', 'Compare-UpdateVersion', 'Select-ReleaseUpdateAssets', 'Invoke-UpdateHttpGetText', 'Invoke-CheckReleaseUpdate')
    $vars = @{ UpdateReleasesPageUrl = $UpdateReleasesPageUrl; UpdateUserAgent = $UpdateUserAgent; UpdateLatestApiUrl = $UpdateLatestApiUrl }
    # The Done block runs later from Invoke-JobPump (PowerShell scopes are dynamic, not closures): keep the flag
    # at script scope so 'up to date' and errors are shown for a manual check.
    $script:UpdateCheckManual = [bool]$Manual
    Start-Background $RunUpdateCheck @($localVer, $UpdateLatestApiUrl, $UpdateUserAgent) {
        param($res, $err)
        $isManual = [bool]$script:UpdateCheckManual
        $script:UpdateBusy = $false
        if ($ui.UpdateCheckBtn) { $ui.UpdateCheckBtn.IsEnabled = $true }
        try { $null = Set-LastUpdateCheckUtc $script:SettingsDir ([DateTime]::UtcNow) } catch { }
        if ($err -or -not $res) {
            $msg = if ($err) { "Offline or unable to reach GitHub ($err)." } else { 'Could not check for updates (offline or network unreachable).' }
            if ($isManual) {
                Show-UpdateBanner -Kind 'error' -Title 'Update check failed' -Sub $msg
                Set-Status $msg
                if ($ui.UpdateHintText) { $ui.UpdateHintText.Text = 'Offline / check failed'; $ui.UpdateHintText.Visibility = 'Visible' }
            }
            return
        }
        if (-not $res.Ok) {
            $msg = if ($res.Error) { [string]$res.Error } else { 'Could not check for updates.' }
            if ($isManual) {
                Show-UpdateBanner -Kind 'error' -Title $(if ($res.Offline) { 'Offline: could not check for updates' } else { 'Update check failed' }) -Sub $msg
                Set-Status $msg
                if ($ui.UpdateHintText) { $ui.UpdateHintText.Text = $(if ($res.Offline) { 'Offline' } else { 'Check failed' }); $ui.UpdateHintText.Visibility = 'Visible' }
            }
            return
        }
        if ($res.HasUpdate) {
            $sub = if ($res.HasAssets) {
                $mb = if ($res.ZipSize -gt 0) { " ($(($res.ZipSize / 1MB).ToString('0.0', [Globalization.CultureInfo]::InvariantCulture)) MB)" } else { '' }
                "Signed release package ready$mb. Updates program files in place and keeps your settings, saves, mods, and caches."
            } else {
                "$($res.MissingError) Open Release notes to view the release."
            }
            if (Test-UpdateUnfinished $repo) { $sub = "The last update did not finish. Please update again. $sub" }
            Show-UpdateBanner -Kind 'available' -Title "$($res.BannerText)" -Sub $sub -UpdateInfo $res
            Set-Status "$($res.BannerText)."
            if ($ui.UpdateHintText) { $ui.UpdateHintText.Text = "v$($res.RemoteVersion) available"; $ui.UpdateHintText.Visibility = 'Visible' }
        } else {
            Clear-UpdateUnfinished $repo
            if ($isManual) {
                Hide-UpdateBanner
                $okMsg = "Xiaohu v$($res.LocalVersion) is up to date."
                Set-Status $okMsg
                if ($ui.UpdateHintText) { $ui.UpdateHintText.Text = "Up to date (v$($res.LocalVersion))"; $ui.UpdateHintText.Visibility = 'Visible' }
            }
        }
    } $fnList $vars
}

function Start-UpdateInstall {
    if ($script:UpdateBusy) { return }
    if ($script:ReadOnlyMode -or $Snapshot -or $SelfTest) { return }
    if (-not $script:UpdateState -or -not $script:UpdateState.HasUpdate) { return }
    if (@(Get-GameProcesses -IncludeBuilds).Count -gt 0 -or ($script:PreloadCmd -and -not $script:PreloadCmd.HasExited)) {
        $msg = 'Cannot update while the game or shader preload is running. Close it first.'
        Show-UpdateBanner -Kind 'error' -Title 'Close the game before updating' -Sub $msg
        Set-Status $msg
        return
    }
    if (-not $script:UpdateState.HasAssets) {
        $msg = if ($script:UpdateState.MissingError) { [string]$script:UpdateState.MissingError } else { 'Signed zip asset is missing on this release.' }
        Show-UpdateBanner -Kind 'error' -Title 'Automatic update unavailable for this release' -Sub $msg
        Set-Status $msg
        return
    }
    $pubKey = Join-Path $repo 'RELEASE\release-key.pub'
    if (-not (Test-Path -LiteralPath $pubKey -PathType Leaf)) {
        $msg = 'Cannot verify release signature: local RELEASE\release-key.pub was not found in this folder.'
        Show-UpdateBanner -Kind 'error' -Title 'Update refused: missing release key' -Sub $msg
        Set-Status $msg
        return
    }
    $script:UpdateBusy = $true
    if ($ui.UpdateCheckBtn) { $ui.UpdateCheckBtn.IsEnabled = $false }
    Set-LaunchButtonsEnabled $false
    $targetVer = [string]$script:UpdateState.RemoteVersion
    Show-UpdateBanner -Kind 'progress' -Title "Updating to Xiaohu v$targetVer..." -Sub 'Starting download...' -Progress 5
    Set-Status "Downloading and verifying Xiaohu v$targetVer..."

    $script:UpdateSync = [hashtable]::Synchronized(@{ Stage = 'download'; Pct = 5; Text = 'Starting download...' })
    if ($null -eq $script:UpdateProgressTimer) {
        $script:UpdateProgressTimer = New-Object Windows.Threading.DispatcherTimer
        $script:UpdateProgressTimer.Interval = [TimeSpan]::FromMilliseconds(150)
        $script:UpdateProgressTimer.Add_Tick({
                if ($script:UpdateBusy -and $null -ne $script:UpdateSync) {
                    $ui.UpdateProgressBar.Value = [int]$script:UpdateSync['Pct']
                    $txt = [string]$script:UpdateSync['Text']
                    if ($txt) { $ui.UpdateBannerSub.Text = $txt; Set-Status $txt }
                }
            })
    }
    $script:UpdateProgressTimer.Start()

    $fnList = @(
        'ConvertTo-UpdateSemVer', 'Get-UpdateDiskErrorText', 'Open-UpdateLock', 'Test-UpdateUnfinished', 'Clear-UpdateUnfinished', 'Restore-UnfinishedUpdate', 'Install-UpdateFiles', 'Get-DroppedShaderFiles',
        'Invoke-UpdateHttpDownloadFile', 'Get-SshKeygenPath', 'Test-Ed25519FileSignature',
        'Read-ReleaseManifestEntries', 'Test-ExtractedManifestHashes', 'Test-IsProtectedUserDataPath',
        'Test-IsDeferredUpdatePath', 'Get-UpdateApplyPlan', 'Expand-UpdateZipSafely',
        'Get-UpdateStagingDir', 'New-UpdateSwapHelperCmd', 'Invoke-PrepareAndApplyUpdate'
    )
    $vars = @{ UpdateUserAgent = $UpdateUserAgent }
    $gameDirNow = if ($script:Readings -and $script:Readings.GameDir) { [string]$script:Readings.GameDir } else { '' }
    Start-Background $RunUpdateApply @($repo, $script:UpdateState, $PID, $gameDirNow, $script:UpdateSync) {
        param($res, $err)
        if ($script:UpdateProgressTimer) { $script:UpdateProgressTimer.Stop() }
        $script:UpdateBusy = $false
        if ($ui.UpdateCheckBtn) { $ui.UpdateCheckBtn.IsEnabled = $true }
        if ($err -or -not $res -or -not $res.Ok) {
            Set-LaunchButtonsEnabled $true
            $why = if ($err) { $err } elseif ($res -and $res.Error) { [string]$res.Error } else { 'Update failed.' }
            $title = if ($res -and $res.NoTool) { 'The update cannot be checked on this PC' } elseif ($res -and $res.Refused) { 'Update refused: verification failed' } elseif ($res -and $res.Offline) { 'Update failed: offline' } else { 'Update failed' }
            Show-UpdateBanner -Kind 'error' -Title $title -Sub $why
            Set-Status "$title -- $why"
            return
        }
        # Given up here, the old version comes back (or at the next start, when its files are in use).
        $giveUp = { try { $res.Lock.Dispose() } catch { }; Remove-StaleUpdateStaging $repo -Now }
        # Final check: never swap while the game runs.
        if (@(Get-GameProcesses -IncludeBuilds).Count -gt 0) {
            & $giveUp
            Set-LaunchButtonsEnabled $true
            Show-UpdateBanner -Kind 'error' -Title 'Game started during update' -Sub 'Close the game and try updating again.'
            return
        }
        Show-UpdateBanner -Kind 'progress' -Title "Finishing update to Xiaohu v$($res.NewVersion)..." -Sub 'Restarting Xiaohu Launcher...' -Progress 100
        Set-Status "Restarting Xiaohu Launcher to finish updating to v$($res.NewVersion)..."
        try {
            Start-CmdWindow "/d /c `"`"$($res.HelperCmd)`"`"" $repo -Hidden | Out-Null
            $window.Close()
        } catch {
            & $giveUp
            Set-LaunchButtonsEnabled $true
            Show-UpdateBanner -Kind 'error' -Title 'Could not start update helper' -Sub $_.Exception.Message
            Set-Status "Could not start update helper: $($_.Exception.Message)"
        }
    } $fnList $vars
}

# ---- Modes ------------------------------------------------------------------------------------------------------

$script:Mode = '3'
$script:RenderScale = 'medium'
$script:FlipCover = 'on'
$script:CompactPlayBar = $false
$script:ModeFromUser = $false
$script:Recommended = ''

function Get-ModeInfo([string]$Id) { $Modes | Where-Object { $_.Id -eq $Id } | Select-Object -First 1 }

function Update-ModeVisuals {
    foreach ($m in $Modes) {
        $on = $m.Id -eq $script:Mode
        $ui["Badge$($m.Id)"].Background = if ($on) { $Brush.accent } else { $Brush.badge }
        $ui["BadgeText$($m.Id)"].Foreground = if ($on) { $Brush.dark } else { $Brush.text }
        $ui["ForPc$($m.Id)"].Visibility = if ($m.Id -eq $script:Recommended) { 'Visible' } else { 'Collapsed' }
    }
    $info = Get-ModeInfo $script:Mode
    $rsInfo = Get-RenderScaleInfo $script:RenderScale
    $label = if ($script:Mode -eq '16') { '16 GB RAM profile' } else { "Mode $($script:Mode)" }
    if ($script:CompactPlayBar) {
        $ui.PlaySummary.Text = "${label}  |  Render scale: $($rsInfo.Label) ($($rsInfo.Scale))"
    } else {
        $ui.PlaySummary.Text = "${label}: $($info.Title)  |  Render scale: $($rsInfo.Label) ($($rsInfo.Scale))"
    }
    $how = if ($script:Mode -eq '16') { 'PLAY_16GB.cmd' } else { "PLAY_FRAMEGEN.cmd $($script:Mode)" }
    $ui.PlayNote.Text = "Starts $how in a console window with the game's messages: keep it open while playing. In the game: F1 / F10 settings menu, F9 stats panel."
    Update-GlanceStrip
}

function Select-Mode([string]$Id, [switch]$FromUser) {
    if ($ModeIds -notcontains $Id) { return }
    $script:Mode = $Id
    $script:ModeFromUser = [bool]$FromUser
    $rb = $ui["Mode$Id"]
    if (-not $rb.IsChecked) { $script:Selecting = $true; $rb.IsChecked = $true; $script:Selecting = $false }
    Update-ModeVisuals
}

function Select-RenderScale([string]$Choice) {
    $id = Resolve-RenderScale $Choice
    $script:RenderScale = $id
    $rb = if ($id -eq 'high') { $ui.ScaleHigh } else { $ui.ScaleMedium }
    if ($rb -and -not $rb.IsChecked) { $script:Selecting = $true; $rb.IsChecked = $true; $script:Selecting = $false }
    Update-ModeVisuals
}

function Save-RenderScale {
    try { $null = Set-SavedRenderScale $script:SettingsDir $script:RenderScale } catch { Set-Status (Get-SaveFailureText $_ 'Could not save launcher.ini: ') }
}

function Select-FlipCover([string]$Choice) {
    $val = Resolve-FlipCover $Choice
    $script:FlipCover = $val
    $want = ($val -eq 'on')
    if ($ui.FlipCoverChk -and ([bool]$ui.FlipCoverChk.IsChecked -ne $want)) {
        $script:Selecting = $true
        $ui.FlipCoverChk.IsChecked = $want
        $script:Selecting = $false
    }
    Update-ModeVisuals
}

function Save-FlipCover {
    try { $null = Set-SavedFlipCover $script:SettingsDir $script:FlipCover } catch { Set-Status (Get-SaveFailureText $_ 'Could not save launcher.ini: ') }
}

$script:PipelineLruCap = 'off'
$script:PipelineLruCapEligibility = @{ Eligible = $true; IsNvidia = $true; IsSsd = $true; Reason = '' }
function Select-PipelineLruCap([string]$Choice) {
    $val = Resolve-PipelineLruCap $Choice
    $script:PipelineLruCap = $val
    $eligible = [bool]($script:PipelineLruCapEligibility -and $script:PipelineLruCapEligibility.Eligible)
    $want = ($eligible -and ($val -eq 'on'))
    if ($ui.PipeLruCapChk -and ([bool]$ui.PipeLruCapChk.IsChecked -ne $want)) {
        $script:Selecting = $true
        $ui.PipeLruCapChk.IsChecked = $want
        $script:Selecting = $false
    }
}

function Save-PipelineLruCap {
    try { $null = Set-SavedPipelineLruCap $script:SettingsDir $script:PipelineLruCap } catch { Set-Status (Get-SaveFailureText $_ 'Could not save launcher.ini: ') }
}

function Update-PipelineLruCapUi($Eligibility) {
    if ($null -eq $Eligibility) {
        $Eligibility = @{ Eligible = $false; IsNvidia = $false; IsSsd = $false; Reason = 'hardware check not ready yet' }
    }
    $script:PipelineLruCapEligibility = $Eligibility
    $eligible = [bool]$Eligibility.Eligible
    if ($ui.PipeLruCapChk) {
        $ui.PipeLruCapChk.IsEnabled = $eligible
        $want = ($eligible -and ($script:PipelineLruCap -eq 'on'))
        if ([bool]$ui.PipeLruCapChk.IsChecked -ne $want) {
            $script:Selecting = $true
            $ui.PipeLruCapChk.IsChecked = $want
            $script:Selecting = $false
        }
    }
    if ($ui.PipeLruCapReason) {
        if ($eligible) {
            $ui.PipeLruCapReason.Text = ''
            $ui.PipeLruCapReason.Visibility = 'Collapsed'
        } else {
            $why = if ($Eligibility.Reason) { [string]$Eligibility.Reason } else { 'requires an NVIDIA card and SSD shader cache' }
            $ui.PipeLruCapReason.Text = "Unavailable: $why."
            $ui.PipeLruCapReason.Visibility = 'Visible'
        }
    }
}

# ---- This PC ----------------------------------------------------------------------------------------------------

$script:Readings = $null
$script:ShaderStatus = $null
$script:DriverAdvice = $null
$script:DriverNoticeSyncing = $false
function Show-DriverAdvice($adv, [hashtable]$Ini = $null) {
    $script:DriverAdvice = $adv
    if ($null -eq $adv -or $adv.Kind -ne 'ask') {
        $ui.DriverNoticeCard.Visibility = 'Collapsed'
        return
    }
    $dismissed = $false
    if (-not ($Snapshot -and ($SnapshotWinBuild -gt 0 -or $SnapshotDriver))) {
        $cfg = if ($null -ne $Ini) { $Ini } else { Read-LauncherIni $script:SettingsDir }
        $dismissed = Test-DriverNoticeDismissed $cfg ([string]$adv.DriverVersion)
    }
    if ($dismissed) {
        $ui.DriverNoticeCard.Visibility = 'Collapsed'
        return
    }
    $ui.DriverNoticeText.Text = [string]$adv.NoticeText
    $script:DriverNoticeSyncing = $true
    $ui.DriverSuppressChk.IsChecked = $false
    $script:DriverNoticeSyncing = $false
    $ui.DriverNoticeCard.Visibility = 'Visible'
}
function Show-ShaderStatus($s) {
    $script:ShaderStatus = $s
    if (-not $s) {
        $ui.ShaderCard.Background = $Brush.cardBg; $ui.ShaderCard.BorderBrush = $Brush.cardBd
        $ui.ShaderDot.Fill = $Brush.none; $ui.SetShaderDot.Fill = $Brush.none
        $ui.ShaderPill.Style = $ui.RootBorder.FindResource('Pill')
        $ui.ShaderPillText.Text = 'UNAVAILABLE'
        $ui.ShaderHashPill.Visibility = 'Collapsed'
        $ui.ShaderTitle.Text = 'Shaders: status unavailable'
        $ui.ShaderDetail.Text = Get-NoEngineText "Build $($script:XiaohuBrand) (victory.exe) first (or press F5) to check shader cache status."
        $ui.ShaderDetail.Visibility = 'Visible'
        $ui.SetShaderBox.Background = $Brush.cardBg; $ui.SetShaderBox.BorderBrush = $Brush.cardBd
        $ui.SetShaderText.Text = Get-NoEngineText "Shader status unavailable ($($script:XiaohuBrand) engine not built yet)." -Short
        $ui.SetShaderText.Foreground = $Brush.muted
        $ui.PreloadBtn.Style = $ui.RootBorder.FindResource('Btn')
        $ui.SetPreloadBtn.Style = $ui.RootBorder.FindResource('Btn')
        Update-GlanceStrip
        return
    }
    $state = [string]$s.State
    $short = [string]$s.Short
    if ($short) {
        $ui.ShaderHashText.Text = "hash $short"
        $ui.ShaderHashPill.Visibility = 'Visible'
    } else {
        $ui.ShaderHashPill.Visibility = 'Collapsed'
    }
    switch ($state) {
        'UpToDate' {
            $ui.ShaderCard.Background = $Brush.okBg; $ui.ShaderCard.BorderBrush = $Brush.okBd
            $ui.ShaderDot.Fill = $Brush.ok; $ui.SetShaderDot.Fill = $Brush.ok
            $ui.ShaderPill.Style = $ui.RootBorder.FindResource('PillOk')
            $ui.ShaderPillText.Text = 'UP TO DATE'
            $ui.SetShaderBox.Background = $Brush.okBg; $ui.SetShaderBox.BorderBrush = $Brush.okBd
            $ui.SetShaderText.Foreground = $Brush.text
            $ui.PreloadBtn.Style = $ui.RootBorder.FindResource('Btn')
            $ui.SetPreloadBtn.Style = $ui.RootBorder.FindResource('Btn')
        }
        'Changed' {
            $ui.ShaderCard.Background = $Brush.warnBg; $ui.ShaderCard.BorderBrush = $Brush.warnBd
            $ui.ShaderDot.Fill = $Brush.warn; $ui.SetShaderDot.Fill = $Brush.warn
            $ui.ShaderPill.Style = $ui.RootBorder.FindResource('PillWarn')
            $ui.ShaderPillText.Text = 'SHADERS CHANGED'
            $ui.SetShaderBox.Background = $Brush.warnBg; $ui.SetShaderBox.BorderBrush = $Brush.warnBd
            $ui.SetShaderText.Foreground = $Brush.warnText
            $ui.PreloadBtn.Style = $ui.RootBorder.FindResource('AccentBtn')
            $ui.SetPreloadBtn.Style = $ui.RootBorder.FindResource('AccentBtn')
        }
        'NotPreloaded' {
            $ui.ShaderCard.Background = $Brush.infoBg; $ui.ShaderCard.BorderBrush = $Brush.infoBd
            $ui.ShaderDot.Fill = $Brush.accent; $ui.SetShaderDot.Fill = $Brush.accent
            $ui.ShaderPill.Style = $ui.RootBorder.FindResource('PillAccent')
            $ui.ShaderPillText.Text = if ($s.LegacyWarm) { 'WARM CACHE' } else { 'NOT PRELOADED' }
            $ui.SetShaderBox.Background = $Brush.infoBg; $ui.SetShaderBox.BorderBrush = $Brush.infoBd
            $ui.SetShaderText.Foreground = $Brush.text
            $ui.PreloadBtn.Style = $ui.RootBorder.FindResource('AccentBtn')
            $ui.SetPreloadBtn.Style = $ui.RootBorder.FindResource('AccentBtn')
        }
        default {
            $ui.ShaderCard.Background = $Brush.cardBg; $ui.ShaderCard.BorderBrush = $Brush.cardBd
            $ui.ShaderDot.Fill = $Brush.none; $ui.SetShaderDot.Fill = $Brush.none
            $ui.ShaderPill.Style = $ui.RootBorder.FindResource('Pill')
            $ui.ShaderPillText.Text = 'UNAVAILABLE'
            $ui.SetShaderBox.Background = $Brush.cardBg; $ui.SetShaderBox.BorderBrush = $Brush.cardBd
            $ui.SetShaderText.Foreground = $Brush.muted
            $ui.PreloadBtn.Style = $ui.RootBorder.FindResource('Btn')
            $ui.SetPreloadBtn.Style = $ui.RootBorder.FindResource('Btn')
        }
    }
    $ui.ShaderTitle.Text = [string]$s.Summary
    if ($s.Detail) { $ui.ShaderDetail.Text = [string]$s.Detail; $ui.ShaderDetail.Visibility = 'Visible' }
    else { $ui.ShaderDetail.Text = ''; $ui.ShaderDetail.Visibility = 'Collapsed' }
    $setLine = if ($state -eq 'UpToDate') { [string]$s.Summary }
    elseif ($s.Detail) { "$([string]$s.Summary) -- $([string]$s.Detail)" }
    else { [string]$s.Summary }
    $ui.SetShaderText.Text = $setLine
    Update-GlanceStrip
}

# Whether a shader status was asked for the mode chosen now (the 16 GB profile leaves ray tracing off).
function Test-ShaderStatusFitsMode($s) { return (-not $s) -or ([bool]$s.Ram16 -eq ($script:Mode -eq '16')) }
# The card's name as This PC read it ('' before that).
function Get-ReadGpuName { if ($script:Readings) { return [string]$script:Readings.GpuName }; return '' }

function Start-ShaderStatusRefresh {
    $ui.ShaderPillText.Text = 'CHECKING'
    $ui.SetShaderText.Text = 'Checking shader cache status...'
    Start-Background $ReadShaders @($scripts, $repo, (Join-Path $script:SettingsDir $SettingsName), ($script:Mode -eq '16'), (Get-ReadGpuName)) { param($s, $err) Show-ShaderStatus $s }
}

function Show-NvidiaHeapStatus($nv, [bool]$HasExe = $true, [int64]$CardMB = 0) {
    $targetMB = if (Get-Command Get-RecommendedNvidiaShaderHeapMB -ErrorAction SilentlyContinue) {
        Get-RecommendedNvidiaShaderHeapMB $CardMB
    } elseif ($CardMB -gt 0 -and $CardMB -lt 7000) {
        1024
    } else {
        2048
    }
    $targetLabel = if ($targetMB -eq 1024) { '1 GB' } else { '2 GB' }
    $ui.NvHeapFixBtn.Tag = [string]$targetMB
    if (-not $nv) {
        Set-Row 'NvHeap' 'none' 'Not read' ''
        $ui.NvHeapActions.Visibility = 'Collapsed'
        $ui.NvHeapFixBtn.IsEnabled = $false
        return
    }
    if (-not $nv.IsNvidia) {
        Set-Row 'NvHeap' 'none' 'Not applicable' 'NVIDIA-only driver setting (not needed on AMD/Intel GPUs).'
        $ui.NvHeapActions.Visibility = 'Collapsed'
        $ui.NvHeapFixBtn.IsEnabled = $false
        return
    }
    if ($nv.Checked -and $nv.NeedsFix) {
        $mb = if ($nv.HeapMB -gt 0) { [int]$nv.HeapMB } else { 512 }
        $heapTarget = if ($nv.ContainsKey('HeapTarget') -and $nv.HeapTarget) { [string]$nv.HeapTarget } else { 'Ours' }
        if ($heapTarget -eq 'Existing') {
            $prof = if ($nv.ContainsKey('ProfileName') -and $nv.ProfileName) { [string]$nv.ProfileName } else { 'another program' }
            $optIn = if ($targetMB -eq 1024) { 'Fix-NVIDIA-ShaderHeap.cmd -MB 1024 -AllowExistingProfile' } else { 'Fix-NVIDIA-ShaderHeap.cmd -AllowExistingProfile' }
            Set-Row 'NvHeap' 'warn' "$mb MiB (in NVIDIA profile `"$prof`")" "Not changed automatically: this exe belongs to `"$prof`". Remove it from `"$prof`" in NVIDIA Profile Inspector and refresh, or opt in for every program in `"$prof`" with: $optIn (nv-profile --remove will not undo it)."
            $ui.NvHeapActions.Visibility = 'Collapsed'
            $ui.NvHeapFixBtn.IsEnabled = $false
            return
        }
        if ($heapTarget -eq 'ByPath') {
            Set-Row 'NvHeap' 'warn' "$mb MiB (full-path NVIDIA profile)" "Not changed automatically: NVIDIA matches this launch path by full path to a different profile than nv-profile writes. Set shader heap to $targetMB MiB for this path in NVIDIA Profile Inspector."
            $ui.NvHeapActions.Visibility = 'Collapsed'
            $ui.NvHeapFixBtn.IsEnabled = $false
            return
        }
        $subTxt = if ($targetMB -eq 1024) {
            'Can cause 0x887A0005 Device Lost crashes. Click below once (UAC prompt) to raise to 1024 MiB (recommended on 6 GB cards to save VRAM/commit).'
        } else {
            'Can cause 0x887A0005 Device Lost crashes. Click below once (UAC prompt) to raise to 2048 MiB.'
        }
        Set-Row 'NvHeap' 'warn' "$mb MiB (default - fix recommended)" $subTxt
        $ui.NvHeapFixBtn.Style = $ui.RootBorder.FindResource('AccentBtn')
        $ui.NvHeapFixBtn.Content = "Fix Shader Heap ($targetLabel)"
        $ui.NvHeapFixBtn.IsEnabled = $true
        $ui.NvHeapActions.Visibility = 'Visible'
        return
    }
    if ($nv.Checked -and -not $nv.NeedsFix -and $nv.HeapMB -ge 1024) {
        $mb = [int]$nv.HeapMB
        $okSub = if ($targetMB -eq 1024 -and $mb -gt 1024) {
            'NVIDIA driver shader heap is configured (prevents 0x887A0005 crashes; 1024 MiB is recommended on 6 GB cards if VRAM/commit is tight).'
        } else {
            'NVIDIA driver shader heap is configured (prevents 0x887A0005 crashes).'
        }
        Set-Row 'NvHeap' 'ok' "OK ($mb MiB)" $okSub
        $ui.NvHeapActions.Visibility = 'Collapsed'
        $ui.NvHeapFixBtn.IsEnabled = $false
        return
    }
    if (-not $HasExe) {
        Set-Row 'NvHeap' 'none' (Get-NoEngineText 'Build engine first' -Short) $(if (Get-NoEngineText '') { '' } else { "Build $($script:XiaohuBrand) (victory.exe) first, then press F5 to check or run Fix-NVIDIA-ShaderHeap.cmd." })
        $ui.NvHeapActions.Visibility = 'Collapsed'
        $ui.NvHeapFixBtn.IsEnabled = $false
        return
    }
    Set-Row 'NvHeap' 'warn' 'Not read' "Could not read NVIDIA shader heap. Click below to apply $targetMB MiB (UAC prompt)."
    $ui.NvHeapFixBtn.Style = $ui.RootBorder.FindResource('Btn')
    $ui.NvHeapFixBtn.Content = "Fix Shader Heap ($targetLabel)"
    $ui.NvHeapFixBtn.IsEnabled = $true
    $ui.NvHeapActions.Visibility = 'Visible'
}

function Start-Readings {
    foreach ($r in $SysRows) { Set-Row $r.Id 'none' 'reading...' '' }
    $ui.Card6Actions.Visibility = 'Collapsed'; $ui.Card6ApplyBtn.IsEnabled = $false
    $ui.NvHeapActions.Visibility = 'Collapsed'; $ui.NvHeapFixBtn.IsEnabled = $false
    $ui.SdkActions.Visibility = 'Collapsed'; $ui.DlssGet.Visibility = 'Collapsed'; $ui.FsrGet.Visibility = 'Collapsed'; $ui.VfgGet.Visibility = 'Collapsed'
    $ui.D3d12Actions.Visibility = 'Collapsed'; $ui.Dlss5Actions.Visibility = 'Collapsed'
    $ui.RecTitle.Text = 'Reading this PC...'; $ui.RecWhy.Text = ''; $ui.RecUse.IsEnabled = $false
    $ui.CheckList.ItemsSource = $null
    $ui.DriverNoticeCard.Visibility = 'Collapsed'
    $ui.ShaderPillText.Text = 'CHECKING'; $ui.ShaderTitle.Text = 'Checking shader cache...'; $ui.ShaderDetail.Visibility = 'Collapsed'
    $ui.SetShaderText.Text = 'Checking shader cache status...'
    Set-Status 'Reading this PC...'
    $ovBuild = if ($Snapshot) { $SnapshotWinBuild } else { 0 }
    $ovDrv = if ($Snapshot) { $SnapshotDriver } else { '' }
    $ovCard = if ($Snapshot) { $SnapshotCard } else { '' }
    $runLog = if ($Snapshot) { $SnapshotLog } else { try { "$(Find-LatestRunLog -LocalAppData $env:LOCALAPPDATA -CheckEnvLog)" } catch { '' } }
    Start-Background $ReadPc @($scripts, $repo, (Get-SettingsPath), (Resolve-VictoryBinary), $ovBuild, $ovDrv, $ovCard, ($script:Mode -eq '16'), $(if ($script:ModeFromUser -or $script:ModeSaved) { $script:Mode } else { '' }), $runLog) { param($r, $err) Show-Readings $r $err }
}

function Show-Readings($r, $err) {
    if (-not $r) { Set-Status "This PC could not be read: $err"; foreach ($x in $SysRows) { Set-Row $x.Id 'none' 'not read' '' }; $ui.Card6Actions.Visibility = 'Collapsed'; $ui.Card6ApplyBtn.IsEnabled = $false; $ui.NvHeapActions.Visibility = 'Collapsed'; $ui.NvHeapFixBtn.IsEnabled = $false; return }
    $script:Readings = $r
    $limit = [int64]$r.Card8BelowMB
    $card6Limit = if ($r.Card6BelowMB -gt 0) { [int64]$r.Card6BelowMB } else { [int64]7000 }
    # Card
    $gpuSub = @()
    $gpuState = 'ok'
    $isCard6 = ($r.CardMB -gt 0 -and $r.CardMB -lt $card6Limit)
    if ($r.CardMB -gt 0) {
        $gpuSub += "$(Format-GB $r.CardMB) of its own memory"
        if ($isCard6) {
            $gpuSub += '6 GB class: turn ray tracing off first, turn frame gen off, step Texture Detail down 1 level if needed, stream budget 2500 MB (opt-in 6 GB profile below)'
            $gpuState = 'warn'
        } elseif ($r.CardMB -lt $limit) {
            $gpuSub += '8 GB class (under 10 GB): the 8 GB profile turns itself on; turn ray tracing off first if VRAM fills, keep frame gen at 2x max, step Texture Detail down 1 level if textures stay soft'
            $gpuState = 'warn'
        }
    } else { $gpuSub += 'its own memory not read' }
    if ($isCard6 -or $r.Card6ProfileOn) {
        $ui.Card6ApplyBtn.Content = if ($r.Card6ProfileOn) { 'Re-apply 6 GB VRAM profile (active)' } else { 'Apply 6 GB VRAM profile' }
        $ui.Card6ApplyBtn.Style = if ($r.Card6ProfileOn) { $ui.RootBorder.FindResource('Btn') } else { $ui.RootBorder.FindResource('AccentBtn') }
        $ui.Card6ApplyBtn.IsEnabled = -not $script:ReadOnlyMode
        $ui.Card6Actions.Visibility = 'Visible'
    } else {
        $ui.Card6Actions.Visibility = 'Collapsed'
        $ui.Card6ApplyBtn.IsEnabled = $false
    }
    if ($r.IsIntel) {
        $gpuSub += if ($r.HasXess) { "Intel card: runs as Series S with Intel XeSS (DLSS and Reflex off)" } else { "Intel card: runs as Series S with AMD FSR 3.1 (run Get-Intel-XeSS.cmd for Intel XeSS; DLSS and Reflex off)" }
    }
    elseif ($r.AmdFsr4) { $gpuSub += 'AMD card: every mode runs, with AMD FSR 3.1 / FSR 4 upscaling and frame generation up to 2x (DLSS and Reflex off)' }
    elseif ($r.IsGtx16) { $gpuSub += 'no DLSS and no ray tracing on this card: every mode runs as Series S with AMD FSR 3.1 upscaling; frame generation (AMD FSR 3, 2x) once you choose it in Settings' }
    elseif ($r.NoDlss) { $gpuSub += "no DLSS on this card: every mode runs as Series S with the game's upscaling"; $gpuState = 'warn' }
    if ($r.NoMeshAdvice) { $gpuSub = @($r.NoMeshAdvice) + $gpuSub; $gpuState = 'warn' }
    if ($r.NoRtAdvice) { $gpuSub += $r.NoRtAdvice; $gpuState = 'warn' }
    if ($r.GpuName) { Set-Row 'Gpu' $gpuState $r.GpuName ($gpuSub -join '; ') } else { Set-Row 'Gpu' 'none' 'not read' ($gpuSub -join '; ') }
    # NVIDIA Shader Heap
    Show-NvidiaHeapStatus $r.NvHeap ([bool]$r.Built) ([int64]$r.CardMB)
    # Pipeline LRU cap eligibility (NVIDIA GPU + SSD shader cache folder)
    $pipeElig = if (Get-Command Get-PipelineLruCapEligibility -ErrorAction SilentlyContinue) {
        Get-PipelineLruCapEligibility -GpuName ([string]$r.GpuName) -CacheSsd $r.CacheSsd
    } else {
        @{ Eligible = $false; IsNvidia = $false; IsSsd = $false; Reason = 'launch-checks.ps1 not loaded' }
    }
    Update-PipelineLruCapUi $pipeElig
    # RAM
    if ($r.RamMB -gt 0) {
        $sub = @()
        if ((Get-RecommendedMode $r.RamMB $r.GpuName $r.CardMB $r.PhysicalCores) -eq '16') { $sub += '16 GB RAM profile recommended (PLAY_16GB.cmd)' }
        elseif ($r.RamMB -lt 30720) { $sub += 'under 32 GB: expect more stutter than with 32 GB' }
        if ($r.CommitMB -gt 0) { $sub += "RAM and page file reach about $(Format-GB $r.CommitMB)$(if ($r.CommitMB -lt 61440) { ' (about 60 GB wanted)' })" }
        Set-Row 'Ram' $(if ($r.RamMB -ge 30720 -and ($r.CommitMB -eq 0 -or $r.CommitMB -ge 61440)) { 'ok' } else { 'warn' }) "$(Format-GB $r.RamMB)" ($sub -join '; ')
    } else { Set-Row 'Ram' 'none' 'not read' '' }
    # HAGS
    switch ($r.Hags) {
        'on' { Set-Row 'Hags' 'ok' 'On' '' }
        'default' { Set-Row 'Hags' 'ok' 'Default (on in Windows 11)' '' }
        'off' {
            if ($r.NeedsHags) { Set-Row 'Hags' 'bad' 'Off' 'DLSS frame generation needs it: Settings > System > Display > Graphics, then restart Windows.' }
            else { Set-Row 'Hags' 'ok' 'Off (not needed)' "This card uses AMD's frame generation, which runs without it." }
        }
        default { Set-Row 'Hags' 'none' 'Not read' '' }
    }
    # AVX2
    switch ($r.Avx2) {
        'yes' { Set-Row 'Cpu' 'ok' 'AVX2 present' '' }
        'ok' { Set-Row 'Cpu' 'ok' 'OK' 'scripts\cpu-check.ps1 found nothing in the way' }
        'no' { Set-Row 'Cpu' 'bad' 'No AVX2' 'This build needs a processor with AVX2 (most from 2013 on): the game cannot start on this one.' }
        default { Set-Row 'Cpu' 'none' 'Could not tell' 'An unknown never blocks the start.' }
    }
    # Game folder
    $ui.GameOpen.IsEnabled = [bool]$r.GameDir
    if ($r.GameDir) {
        if ($r.GameExeState -eq 'incomplete') {
            $sz = if (Get-Command Format-ShortBytes -ErrorAction SilentlyContinue) { Format-ShortBytes ([int64]$r.GameExeBytes) } else { "$($r.GameExeBytes) bytes" }
            Set-Row 'Game' 'bad' "Incomplete copy ($sz)" "game_scarlett_master.exe in $($r.GameDir) is $sz (expected ~117 MB): an incomplete copy or interrupted extraction. Copy the game folder again."
        } elseif ($r.GameExeState -eq 'cloud') {
            Set-Row 'Game' 'bad' 'Cloud file (not on this PC)' "game_scarlett_master.exe in $($r.GameDir) is a cloud placeholder (OneDrive or similar). Right-click the game folder > Always keep on this device, or copy it outside cloud storage."
        } else {
            Set-Row 'Game' 'ok' $r.GameDir $r.GameFrom
        }
    }
    else {
        $sub = 'Browse to the folder with game_scarlett_master.exe: it is saved in game_dir.txt, as PLAY_FRAMEGEN.cmd saves it. (Not set, the console window asks for it.)'
        if ($r.GameTxtBad) { $sub = "game_dir.txt names a folder without the game: $($r.GameTxtBad). " + $sub }
        if ($r.TomlGame) { $sub += " victory.toml names $($r.TomlGame), but PLAY_FRAMEGEN.cmd reads game_dir.txt: Browse there to save it." }
        Set-Row 'Game' 'warn' 'Not set' $sub
    }
    # DLSS / FSR (Auto probes DLSS-G first and falls back to native AMD FSR 3 on stock RTX 20/30)
    $needDlssBtn = (-not $r.NoDlss) -and (-not $r.Dlss)
    $needFsrBtn = ($r.NeedsFsr -or $r.NoDlss) -and (-not $r.Fsr)
    $needVfgBtn = $r.VfgAuto -and (-not $r.Vfg)
    $ui.DlssGet.Visibility = if ($needDlssBtn) { 'Visible' } else { 'Collapsed' }
    $ui.FsrGet.Visibility = if ($needFsrBtn) { 'Visible' } else { 'Collapsed' }
    $ui.VfgGet.Visibility = if ($needVfgBtn) { 'Visible' } else { 'Collapsed' }
    $ui.SdkActions.Visibility = if ($needDlssBtn -or $needFsrBtn -or $needVfgBtn) { 'Visible' } else { 'Collapsed' }
    if ($r.NoDlss) {
        if ($r.Fsr) { Set-Row 'Dlss' 'ok' 'AMD FSR present' "DLSS is not used on this card; AMD FidelityFX FSR files are ready." }
        else { Set-Row 'Dlss' 'warn' 'AMD FSR not installed' "Click Get AMD FSR below (about 85 MB, once), or fetched on first start." }
    } elseif ($r.Dlss -and $r.VfgAuto) {
        $vfgNote = if ($r.Vfg) { 'Optional NVIDIA VFG files present (Ada/Blackwell only).' } else { 'Optional NVIDIA VFG files not installed.' }
        $fsrNote = if ($needFsrBtn) { ' AMD FSR 3 files not installed yet.' } else { '' }
        Set-Row 'Dlss' $(if ($needFsrBtn) { 'warn' } else { 'ok' }) 'Present' "nvidia-sdk\Streamline present. $vfgNote$fsrNote"
    } elseif ($r.Dlss) {
        if ($needFsrBtn) { Set-Row 'Dlss' 'warn' 'DLSS present; AMD FSR missing' 'nvidia-sdk\Streamline present. Click Get AMD FSR below for FSR 3 frame generation.' }
        else { Set-Row 'Dlss' 'ok' 'Present' 'nvidia-sdk\Streamline (NVIDIA''s files, fetched once)' }
    } else {
        $subDlss = if ($needFsrBtn) { 'Click Get NVIDIA DLSS (about 70 MB) and Get AMD FSR (about 85 MB) below, or fetched on first start.' }
            else { 'Click Get NVIDIA DLSS below (about 70 MB, once), or fetched on first start.' }
        Set-Row 'Dlss' 'warn' 'Not installed' $subDlss
    }
    # DLSS 5 with the player's own file
    if ($r.Dlss5) {
        Set-Row 'Dlss5' $r.Dlss5.Dot $r.Dlss5.Value $r.Dlss5.Sub
        $ui.Dlss5Actions.Visibility = 'Visible'
    } else {
        Set-Row 'Dlss5' 'none' 'Not for this card' 'DLSS 5 needs an NVIDIA RTX card (RTX 50 so far).'
        $ui.Dlss5Actions.Visibility = 'Collapsed'
    }
    # Direct3D 12 Agility SDK (D3D12Core.dll, SDK 620)
    $ui.D3d12Actions.Visibility = if ($r.D3d12) { 'Collapsed' } else { 'Visible' }
    if ($r.D3d12) {
        Set-Row 'D3d12' 'ok' 'Present' 'D3D12Core.dll (Direct3D 12 Agility SDK) found.'
    } else {
        Set-Row 'D3d12' 'warn' 'Not installed' 'Required for ID3D12Device15 on Windows 10/11. Click Get D3D12 below (about 25 MB, once).'
    }
    # Xiaohu engine (victory.exe)
    if ($r.Built) {
        $bp = if ($r.BuiltPath) { $r.BuiltPath } else { 'target\release\victory.exe' }
        Set-Row 'Built' 'ok' 'Built' "$bp, $($r.Built)"
    }
    elseif ((Get-Command Test-ReleaseFolder -ErrorAction SilentlyContinue) -and (Test-ReleaseFolder $repo)) { Set-Row 'Built' 'bad' (Get-StartText 'exe_missing_short') (Get-StartText 'exe_missing') }
    else { Set-Row 'Built' 'warn' 'Not built yet' 'Built at the first start (a few minutes; needs Rust, see README.md).' }
    # Version
    $ui.VersionText.Text = if ($r.Version) { $r.Version } else { 'version not known' }
    # Checks not already said above (page file, free space, battery, power plan, driver advice, the first start).
    $skip = '^(Memory: |16 GB RAM profile: |The card has |Hardware-accelerated GPU scheduling)'
    $ui.CheckList.ItemsSource = @($r.CheckLines | Where-Object { $_ -and $_ -notmatch $skip })
    Show-DriverAdvice $r.DriverAdvice
    $script:Recommended = Get-RecommendedMode $r.RamMB $r.GpuName $r.CardMB $r.PhysicalCores
    $title = if ($script:Recommended -eq '16') { '16 GB RAM profile (Recommended)' }
    elseif ($script:Recommended -eq '7') { 'Mode 7: LOW SPEC, Series S 1080p (Recommended)' }
    elseif ($script:Recommended -eq '9') { 'Mode 9: Series X 1080p + frame gen (Recommended)' }
    elseif ($r.IsIntel) {
        if ($r.HasXess) { 'Mode 3: Series S 1080p + Intel XeSS + frame gen (Recommended)' } else { 'Mode 3: Series S 1080p + AMD FSR 3.1 + frame gen (Recommended)' }
    } else { 'Mode 3: Series S 1080p + frame gen (Recommended)' }
    $why = @(Get-RecommendedWhy $script:Recommended (Format-GB $r.RamMB))
    if ($r.CardMB -gt 0 -and $r.CardMB -lt $card6Limit) {
        $why += "This 6 GB card has $(Format-GB $r.CardMB) of VRAM: turn ray tracing off first, turn frame generation off, use Series S 1080p with Performance scale, step Texture Detail down 1 level if VRAM fills, and keep stream budget at 2500 MB. Use the opt-in 6 GB VRAM profile button on This PC or Settings."
    } elseif ($script:Recommended -ne '7' -and $r.CardMB -gt 0 -and $r.CardMB -lt $limit) {
        $why += "This card has $(Format-GB $r.CardMB) of VRAM (8 GB class, under 10 GB): the 8 GB profile turns on automatically. Turn ray tracing off first if VRAM fills, keep frame generation at 2x max (or off if tight), and step Texture Detail down 1 level in F1 > Picture if textures stay soft. Mode 7 (LOW SPEC) is also available."
    }
    if ($r.IsIntel) {
        $why += if ($r.HasXess) { 'This Intel card uses Series S with Intel XeSS (falls back to AMD FidelityFX FSR 3.1; DLSS, DLSS frame generation, and NVIDIA Reflex are off).' } else { 'This Intel card uses Series S with AMD FidelityFX FSR 3.1 (run Get-Intel-XeSS.cmd for Intel XeSS; DLSS, DLSS frame generation, and NVIDIA Reflex are off).' }
    }
    elseif ($r.AmdFsr4) { $why += 'This AMD card uses AMD FSR 3.1 / FSR 4 for upscaling and frame generation (up to 2x) in every mode.' }
    elseif ($r.IsGtx16) { $why += 'This card has no DLSS and no ray tracing: every mode runs as Series S with AMD FSR 3.1 upscaling. Frame generation (AMD FSR 3, 2x) starts once you choose it in Settings.' }
    elseif ($r.NoDlss) { $why += 'This card has no DLSS: every mode runs as Series S with the game''s own upscaling.' }
    if ($r.VfgAuto -and $r.Vfg) {
        $why += 'Optional NVIDIA VFG files are installed (selectable in F1 > Frame Gen Type).'
    }
    if ($script:Recommended -ne '16' -and $r.NeedsHags -and $r.Hags -eq 'off') { $why += 'Turn GPU scheduling on first, or frame generation stays off.' }
    $ui.RecTitle.Text = $title; $ui.RecWhy.Text = ($why -join ' ')
    $ui.RecUse.IsEnabled = $script:Mode -ne $script:Recommended
    if (-not $script:ModeFromUser -and -not $script:ModeSaved) { Select-Mode $script:Recommended }
    Update-ModeVisuals
    $ui.RecUse.IsEnabled = $script:Mode -ne $script:Recommended
    Show-ShaderStatus $r.ShaderStatus
    # Read before the mode was known, and the 16 GB profile has shaders of its own on an RTX 50: ask once more.
    if (-not (Test-ShaderStatusFitsMode $r.ShaderStatus)) { Start-ShaderStatusRefresh }
    Update-GlanceStrip
    if ($null -eq $script:F1Schema -and $r.BuiltFullPath -and $r.BuiltFullPath -ne $script:F1SchemaTriedExe) { Start-F1SchemaLoad }
    elseif ($null -ne $script:F1Schema) { Build-F1SettingsUi (Read-SettingsFile (Get-SettingsPath)) }
    $errs = @($r.Errors)
    Set-Status $(if ($errs.Count) { "This PC read, with gaps: $($errs -join '; ')" } else { 'This PC read.' })
}

# ---- Settings page ----------------------------------------------------------------------------------------------

$script:SetStamp = ''
$script:F1Schema = $null
$script:F1SchemaTriedExe = ''
$script:F1Model = $null
$script:F1ActivePage = 'xiaohu'
$script:F1Controls = @{}
$script:PadControls = @{}
# Whether the Controller tab shows the model there is now. Its many lists are made when it is opened.
$script:PadBuilt = $false
$script:F1Syncing = $false
$script:F1LocaleTag = ''

function Get-SettingsPath {
    if ($script:SettingsFileOverride) { return $script:SettingsFileOverride }
    Join-Path $script:SettingsDir $SettingsName
}
function Get-FileStamp([string]$Path) { try { if (Test-Path -LiteralPath $Path) { $i = Get-Item -LiteralPath $Path; "$($i.LastWriteTimeUtc.Ticks)/$($i.Length)" } else { 'none' } } catch { '' } }

function Get-DesiredLocaleTag($Entries) {
    if ($Snapshot -and $SnapshotLang) { return $SnapshotLang.Trim() }
    $map = Get-EntriesKeyMap $Entries
    if ($map.ContainsKey('XIAOHU_LANGUAGE') -and $map['XIAOHU_LANGUAGE'].Trim()) { return $map['XIAOHU_LANGUAGE'].Trim() }
    if ($map.ContainsKey('VICTORY_LANGUAGE') -and $map['VICTORY_LANGUAGE'].Trim()) { return $map['VICTORY_LANGUAGE'].Trim() }
    return ''
}

function Show-F1Unavailable([string]$Reason) {
    $script:F1Schema = $null
    $script:F1Model = $null
    $script:F1Controls = @{}
    $ui.F1MirrorPanel.Visibility = 'Collapsed'
    $ui.AdvancedExpander.Visibility = 'Collapsed'
    $ui.F1UnavailableText.Text = "$Reason Only the Play controls are available until victory.exe can report its F1 settings."
    $ui.F1UnavailableBox.Visibility = 'Visible'
    $script:PadBuilt = $false
    Show-PadPage $Reason
}

# One setting's row. Its control goes into $Controls (setting id -> controls), which Sync-F1ControlsFromEntries keeps
# current. -NoAbout leaves the text under the name out (it is in the tooltip still).
function New-F1SettingRowControl($Item, [hashtable]$Controls, [switch]$NoAbout) {
    $grid = New-Object Windows.Controls.Grid
    $grid.Margin = New-Object Windows.Thickness(0, 6, 0, 6)
    $col0 = New-Object Windows.Controls.ColumnDefinition
    $col0.Width = New-Object Windows.GridLength(1, [Windows.GridUnitType]::Star)
    $col1 = New-Object Windows.Controls.ColumnDefinition
    $col1.Width = [Windows.GridLength]::Auto
    [void]$grid.ColumnDefinitions.Add($col0)
    [void]$grid.ColumnDefinitions.Add($col1)

    $left = New-Object Windows.Controls.StackPanel
    $left.Margin = New-Object Windows.Thickness(0, 0, 16, 0)
    $left.VerticalAlignment = 'Center'

    $hdr = New-Object Windows.Controls.WrapPanel
    $hdr.VerticalAlignment = 'Center'
    $lbl = New-Object Windows.Controls.TextBlock
    $lbl.Text = $Item.Label
    $lbl.FontWeight = 'SemiBold'
    $lbl.FontSize = 14
    $lbl.Foreground = $Brush.text
    $lbl.TextWrapping = 'Wrap'
    $lbl.Margin = New-Object Windows.Thickness(0, 0, 8, 0)
    $lbl.VerticalAlignment = 'Center'
    [void]$hdr.Children.Add($lbl)

    $pill = New-Object Windows.Controls.Border
    $pill.Style = $ui.RootBorder.FindResource($(if ($Item.RestartNeeded) { 'PillWarn' } else { 'PillOk' }))
    $pill.Margin = New-Object Windows.Thickness(0, 2, 0, 2)
    $pill.VerticalAlignment = 'Center'
    $pillText = New-Object Windows.Controls.TextBlock
    $pillText.Style = $ui.RootBorder.FindResource('PillText')
    $pillText.Text = if ($Item.RestartNeeded) { 'NEXT START' } else { 'LIVE' }
    $pill.Child = $pillText
    [void]$hdr.Children.Add($pill)
    [void]$left.Children.Add($hdr)

    if ($Item.About -and -not $NoAbout) {
        $sub = New-Object Windows.Controls.TextBlock
        $sub.Style = $ui.RootBorder.FindResource('Muted')
        $sub.Text = $Item.About
        $sub.FontSize = 12
        $sub.Margin = New-Object Windows.Thickness(0, 2, 0, 0)
        [void]$left.Children.Add($sub)
    }
    $hintBlock = New-Object Windows.Controls.TextBlock
    $hintBlock.Foreground = $Brush.warn
    $hintBlock.TextWrapping = 'Wrap'
    $hintBlock.FontSize = 12
    $hintBlock.Margin = New-Object Windows.Thickness(0, 4, 0, 0)
    $hintBlock.Text = if ($Item.Hint) { [string]$Item.Hint } else { '' }
    $hintBlock.Visibility = if ($Item.Hint) { 'Visible' } else { 'Collapsed' }
    [void]$left.Children.Add($hintBlock)
    [Windows.Controls.Grid]::SetColumn($left, 0)
    [void]$grid.Children.Add($left)

    if ($Item.Kind -eq 'toggle') {
        $tb = New-Object Windows.Controls.Primitives.ToggleButton
        $tb.Style = $ui.RootBorder.FindResource('F1Toggle')
        $tb.VerticalAlignment = 'Center'
        $tb.Tag = $Item
        $onChoice = $Item.Choices | Where-Object { $_.Id -ieq 'on' } | Select-Object -First 1
        $offChoice = $Item.Choices | Where-Object { $_.Id -ieq 'off' } | Select-Object -First 1
        $onLabel = if ($onChoice) { $onChoice.Label } else { 'On' }
        $offLabel = if ($offChoice) { $offChoice.Label } else { 'Off' }
        $isOn = $Item.CurrentId -ieq 'on'
        $tb.IsChecked = $isOn
        $tb.Content = if ($isOn) { $onLabel } else { $offLabel }
        $tb.ToolTip = "$($Item.Key) ($($Item.About))"
        $tb.Add_Click({
                param($s, $e)
                if ($script:F1Syncing) { return }
                $it = $s.Tag
                $nextId = if ($s.IsChecked) { 'on' } else { 'off' }
                Invoke-F1SettingChange $it $nextId
            })
        [Windows.Controls.Grid]::SetColumn($tb, 1)
        [void]$grid.Children.Add($tb)
        if (-not $Controls.ContainsKey($Item.Id)) { $Controls[$Item.Id] = New-Object System.Collections.ArrayList }
        [void]$Controls[$Item.Id].Add(@{ Kind = 'toggle'; Control = $tb; OnLabel = $onLabel; OffLabel = $offLabel; HintBlock = $hintBlock })
    } else {
        $cb = New-Object Windows.Controls.ComboBox
        $cb.Style = $ui.RootBorder.FindResource('F1Combo')
        $cb.VerticalAlignment = 'Center'
        $cb.Tag = $Item
        $cb.ToolTip = "$($Item.Key) ($($Item.About))"
        $selIdx = 0
        for ($ci = 0; $ci -lt $Item.Choices.Count; $ci++) {
            $ch = $Item.Choices[$ci]
            $cbi = New-Object Windows.Controls.ComboBoxItem
            $cbi.Content = [string]$ch.Label
            $cbi.Tag = $ch
            [void]$cb.Items.Add($cbi)
            if ($ch.Id -ieq $Item.CurrentId) { $selIdx = $ci }
        }
        $cb.SelectedIndex = $selIdx
        $cb.Add_SelectionChanged({
                param($s, $e)
                if ($script:F1Syncing) { return }
                $sel = $s.SelectedItem
                if ($null -eq $sel -or $null -eq $sel.Tag) { return }
                Invoke-F1SettingChange $s.Tag ([string]$sel.Tag.Id)
            })
        [Windows.Controls.Grid]::SetColumn($cb, 1)
        [void]$grid.Children.Add($cb)
        if (-not $Controls.ContainsKey($Item.Id)) { $Controls[$Item.Id] = New-Object System.Collections.ArrayList }
        [void]$Controls[$Item.Id].Add(@{ Kind = 'choice'; Control = $cb; HintBlock = $hintBlock })
    }
    return $grid
}

$script:F1RowRecords = New-Object System.Collections.ArrayList
$script:F1SectionCards = New-Object System.Collections.ArrayList

function Update-F1SearchFilter {
    $q = if ($ui.F1SearchBox) { "$($ui.F1SearchBox.Text)".Trim() } else { '' }
    if ($ui.F1SearchHint) { $ui.F1SearchHint.Visibility = if ($q) { 'Collapsed' } else { 'Visible' } }
    if ($ui.F1SearchClear) { $ui.F1SearchClear.Visibility = if ($q) { 'Visible' } else { 'Collapsed' } }
    $total = $script:F1RowRecords.Count
    $shown = 0
    foreach ($cardRec in @($script:F1SectionCards)) {
        $cardVisible = 0
        foreach ($rowRec in @($cardRec.Rows)) {
            $match = (-not $q) -or ($rowRec.Haystack.IndexOf($q, [StringComparison]::OrdinalIgnoreCase) -ge 0)
            $rowRec.Row.Visibility = if ($match) { 'Visible' } else { 'Collapsed' }
            if ($null -ne $rowRec.Sep) {
                $rowRec.Sep.Visibility = if ($match -and $cardVisible -gt 0) { 'Visible' } else { 'Collapsed' }
            }
            if ($match) { $cardVisible++; $shown++ }
        }
        $cardRec.Card.Visibility = if ($cardVisible -gt 0) { 'Visible' } else { 'Collapsed' }
    }
    if ($ui.F1SearchEmpty) { $ui.F1SearchEmpty.Visibility = if ($total -gt 0 -and $shown -eq 0) { 'Visible' } else { 'Collapsed' } }
    if ($ui.F1SearchCount) {
        if ($total -eq 0) { $ui.F1SearchCount.Text = '' }
        elseif ($q) { $ui.F1SearchCount.Text = "Showing $shown of $total" }
        else { $ui.F1SearchCount.Text = "$total setting$(if ($total -ne 1) { 's' })" }
    }
}

# A page's settings as cards, one a section, put into $HostPanel. Returns the cards with their rows (for the filter).
function Add-F1SectionCards($Page, $HostPanel, [hashtable]$Controls) {
    $cards = New-Object System.Collections.ArrayList
    $groups = New-Object System.Collections.ArrayList
    if ($Page.Sections -and $Page.Sections.Count -gt 0) {
        foreach ($sec in @($Page.Sections)) {
            [void]$groups.Add(@{ Label = $sec.Label; Items = @($sec.Items); BottomMargin = 12 })
        }
    } else {
        [void]$groups.Add(@{ Label = ''; Items = @($Page.Items); BottomMargin = 0 })
    }
    foreach ($grp in @($groups)) {
        $card = New-Object Windows.Controls.Border
        $card.Style = $ui.RootBorder.FindResource('Card')
        if ($grp.BottomMargin -gt 0) { $card.Margin = New-Object Windows.Thickness(0, 0, 0, $grp.BottomMargin) }
        $sp = New-Object Windows.Controls.StackPanel
        if ($grp.Label) {
            $title = New-Object Windows.Controls.TextBlock
            $title.Style = $ui.RootBorder.FindResource('Caps')
            $title.Foreground = $Brush.accent
            $title.Text = $grp.Label
            $title.Margin = New-Object Windows.Thickness(0, 0, 0, 8)
            [void]$sp.Children.Add($title)
        }
        $cardRows = New-Object System.Collections.ArrayList
        $firstRow = $true
        $lastAbout = ''
        foreach ($it in @($grp.Items)) {
            $sep = $null
            if (-not $firstRow) {
                $sep = New-Object Windows.Controls.Border
                $sep.Height = 1
                $sep.Background = $Brush.cardBd
                $sep.Margin = New-Object Windows.Thickness(0, 2, 0, 2)
                [void]$sp.Children.Add($sep)
            }
            $firstRow = $false
            # The same text row after row (the controller's buttons) is said once.
            $row = New-F1SettingRowControl $it $Controls -NoAbout:($lastAbout -and $it.About -eq $lastAbout)
            $lastAbout = [string]$it.About
            [void]$sp.Children.Add($row)
            $hay = "$($it.Label) $($it.About) $($it.Id) $($it.Key) $($grp.Label)"
            [void]$cardRows.Add(@{ Row = $row; Sep = $sep; Haystack = $hay })
        }
        $card.Child = $sp
        [void]$HostPanel.Children.Add($card)
        [void]$cards.Add(@{ Card = $card; Rows = $cardRows })
    }
    return , $cards
}

# The Controller tab: the model's own page for it, made anew when the model or the language is another.
function Show-PadPage([string]$Reason = '') {
    if ($script:PadBuilt) { return }
    $ui.PadSectionsHost.Children.Clear()
    $script:PadControls = @{}
    $page = if ($script:F1Model) { $script:F1Model.Pages | Where-Object { $_.Id -eq 'controller' } | Select-Object -First 1 } else { $null }
    if (-not $page) {
        $ui.PadUnavailableText.Text = if ($Reason) { "$Reason The controller settings are read from it." }
        elseif ($script:F1Model) { 'This victory.exe has no controller settings yet: it is older than the launcher.' }
        else { 'The controller settings are read from victory.exe, which has not answered yet.' }
        $ui.PadUnavailableBox.Visibility = 'Visible'
        return
    }
    $ui.PadUnavailableBox.Visibility = 'Collapsed'
    $ui.PadTitle.Text = $page.Label
    $ui.PadAbout.Text = $page.About
    $script:F1Syncing = $true
    try { [void](Add-F1SectionCards $page $ui.PadSectionsHost $script:PadControls) } finally { $script:F1Syncing = $false }
    $script:PadBuilt = $true
}

function Show-F1SubPage([string]$PageId) {
    if (-not $script:F1Model) { return }
    $page = $script:F1Model.Pages | Where-Object { $_.Id -eq $PageId } | Select-Object -First 1
    if (-not $page) { $page = $script:F1Model.Pages | Select-Object -First 1 }
    if (-not $page) { return }
    $script:F1ActivePage = $page.Id
    $ui.F1PageAbout.Text = $page.About
    $ui.F1SectionsHost.Children.Clear()
    $script:F1Controls = @{}
    $script:F1RowRecords = New-Object System.Collections.ArrayList
    $script:F1SectionCards = New-Object System.Collections.ArrayList
    $script:F1Syncing = $true
    try {
        $script:F1SectionCards = Add-F1SectionCards $page $ui.F1SectionsHost $script:F1Controls
        foreach ($cardRec in @($script:F1SectionCards)) { foreach ($rec in @($cardRec.Rows)) { [void]$script:F1RowRecords.Add($rec) } }
    } finally {
        $script:F1Syncing = $false
    }
    Update-F1SearchFilter
}

# The card's own memory as the PC readings have it (0 until they arrive) and the 8 GB profile's limit.
function Get-F1CardMB {
    $mb = [int64]0; $below = [int64]10000
    try {
        if ($script:Readings) {
            if ($script:Readings.CardMB) { $mb = [int64]$script:Readings.CardMB }
            if ($script:Readings.Card8BelowMB) { $below = [int64]$script:Readings.Card8BelowMB }
        }
    } catch { }
    return @{ CardMB = $mb; BelowMB = $below }
}

# The card and the question of Reset, in the language of the F1 rows beside it.
function Set-ResetTexts($Locale) {
    $script:ResetTexts = @{}
    foreach ($k in 'title', 'about', 'ask') { $script:ResetTexts[$k] = Resolve-LocaleText $Locale.Messages "launcher.reset.$k" $ResetEnglish[$k] }
    $ui.SetResetTitle.Text = $script:ResetTexts.title
    $ui.SetReset.Content = $script:ResetTexts.title
    $ui.SetResetAbout.Text = $script:ResetTexts.about
}

function Build-F1SettingsUi($Entries) {
    if (-not $script:F1Schema) { return }
    $langReq = Get-DesiredLocaleTag $Entries
    $loc = Read-LocaleCatalog $repo $langReq
    $script:F1LocaleTag = $loc.Tag
    Set-ResetTexts $loc
    $ini = Read-LauncherIni $script:SettingsDir
    $gpuNameForUi = if ($script:Readings -and $script:Readings.GpuName) { [string]$script:Readings.GpuName } else { '' }
    $cardMbForUi = Get-F1CardMB
    $model = New-F1SettingsModel $script:F1Schema $Entries $loc $ini $gpuNameForUi -CardMB $cardMbForUi.CardMB -Card8BelowMB $cardMbForUi.BelowMB -XessRoot $script:SettingsDir

    # One-time migration of any F1 setting previously stored in launcher.ini (never in read-only snapshot mode).
    if (-not $script:ReadOnlyMode -and $model.LegacyMigrations -and $model.LegacyMigrations.Count -gt 0) {
        try {
            $moved = Invoke-LegacyIniMigration $script:SettingsDir $model $Entries
            if ($moved -gt 0) {
                $Entries = Read-SettingsFile (Get-SettingsPath)
                $model = New-F1SettingsModel $script:F1Schema $Entries $loc (Read-LauncherIni $script:SettingsDir) $gpuNameForUi -CardMB $cardMbForUi.CardMB -Card8BelowMB $cardMbForUi.BelowMB -XessRoot $script:SettingsDir
                $ui.SetStatus.Text = "Moved $moved setting(s) from launcher.ini into victory-settings.txt."
            }
        } catch { }
    }

    $script:F1Model = $model
    $script:ManagedKeys = $model.ManagedKeys

    $ui.F1UnavailableBox.Visibility = 'Collapsed'
    $ui.F1MirrorPanel.Visibility = 'Visible'
    $ui.AdvancedExpander.Visibility = 'Visible'

    $ui.F1TabBar.Children.Clear()
    $script:F1Syncing = $true
    try {
        # The controller's page is a tab of its own at the left.
        foreach ($p in @($model.Pages | Where-Object { $_.Id -ne 'controller' })) {
            $rb = New-Object Windows.Controls.RadioButton
            $rb.Style = $ui.RootBorder.FindResource('SubTab')
            $cnt = @($p.Items).Count
            $rb.Content = "$($p.Label) ($cnt)"
            $rb.Tag = $p.Id
            $rb.IsChecked = ($p.Id -eq $script:F1ActivePage)
            $rb.Add_Checked({
                    param($s, $e)
                    if ($script:F1Syncing) { return }
                    Show-F1SubPage ([string]$s.Tag)
                })
            [void]$ui.F1TabBar.Children.Add($rb)
        }
    } finally {
        $script:F1Syncing = $false
    }
    Show-F1SubPage $script:F1ActivePage
    $script:PadBuilt = $false
    if ($ui.PageController.Visibility -eq 'Visible') { Show-PadPage }
}

function Sync-F1ControlsFromEntries($Entries) {
    if (-not $script:F1Schema) { return }
    $wantLang = Resolve-LocaleTag (Get-DesiredLocaleTag $Entries)
    if ($null -eq $script:F1Model -or $wantLang -ine $script:F1LocaleTag) {
        Build-F1SettingsUi $Entries
        return
    }
    $loc = Read-LocaleCatalog $repo $wantLang
    $ini = Read-LauncherIni $script:SettingsDir
    $gpuNameForUi = if ($script:Readings -and $script:Readings.GpuName) { [string]$script:Readings.GpuName } else { '' }
    $cardMbForUi = Get-F1CardMB
    $script:F1Model = New-F1SettingsModel $script:F1Schema $Entries $loc $ini $gpuNameForUi -CardMB $cardMbForUi.CardMB -Card8BelowMB $cardMbForUi.BelowMB -XessRoot $script:SettingsDir
    $script:F1Syncing = $true
    try {
        foreach ($shown in @(@($script:F1Controls, $script:PadControls) | ForEach-Object { $_.GetEnumerator() })) {
            $id = [string]$shown.Key
            if (-not $script:F1Model.ItemsById.ContainsKey($id)) { continue }
            $item = $script:F1Model.ItemsById[$id]
            foreach ($entry in @($shown.Value)) {
                if ($entry.Kind -eq 'toggle') {
                    $on = $item.CurrentId -ieq 'on'
                    $entry.Control.IsChecked = $on
                    $entry.Control.Content = if ($on) { $entry.OnLabel } else { $entry.OffLabel }
                } else {
                    for ($i = 0; $i -lt $entry.Control.Items.Count; $i++) {
                        $cbi = $entry.Control.Items[$i]
                        $cid = if ($cbi.Tag) { [string]$cbi.Tag.Id } else { [string]$cbi.Id }
                        if ($cid -ieq $item.CurrentId) {
                            $entry.Control.SelectedIndex = $i
                            break
                        }
                    }
                }
                if ($entry.HintBlock) {
                    $entry.HintBlock.Text = if ($item.Hint) { [string]$item.Hint } else { '' }
                    $entry.HintBlock.Visibility = if ($item.Hint) { 'Visible' } else { 'Collapsed' }
                }
            }
        }
    } finally {
        $script:F1Syncing = $false
    }
}

function Invoke-F1SettingChange($Item, [string]$ChoiceId) {
    $path = Get-SettingsPath
    try {
        $entries = Read-SettingsFile $path
        $hdr = if ($script:F1Model) { $script:F1Model.Header } else { $DefaultSettingsHeader }
        Apply-F1SettingToEntries $Item.Spec $ChoiceId $entries $hdr
        Write-SettingsFile $path $entries
        # Clean up any legacy key copy in launcher.ini if one still exists.
        $ini = Read-LauncherIni $script:SettingsDir
        $iniDirty = $false
        foreach ($ck in (@($Item.Id) + @($Item.Spec.read_keys))) {
            $lk = "$ck".ToLowerInvariant()
            if ($lk -ne 'mode' -and $ini.ContainsKey($lk)) { $ini.Remove($lk); $iniDirty = $true }
        }
        if ($iniDirty) { Write-LauncherIni $script:SettingsDir $ini }
        $script:SetStamp = ''
        Update-SettingsUi
        $fgHint = if ($script:F1Model -and $Item.Id -in @('upscaler', 'frame_generation')) { [string]$script:F1Model.FgNeedsUpscalerHint } else { '' }
        $ui.SetStatus.Text = if ($fgHint) { "$($Item.Label) -> $ChoiceId saved to $path. $fgHint" } else { "$($Item.Label) -> $ChoiceId saved to $path." }
        Start-ShaderStatusRefresh
    } catch {
        $ui.SetStatus.Text = Get-SaveFailureText $_ 'Not saved: '
    }
    $ui.PadStatus.Text = $ui.SetStatus.Text
}

function Start-F1SchemaLoad {
    $exe = Resolve-VictoryBinary
    $script:F1SchemaTriedExe = $exe
    if (-not $exe) {
        Show-F1Unavailable (Get-NoEngineText "victory.exe was not found yet (build or extract $($script:XiaohuBrand) first).")
        return
    }
    Start-Background $ReadF1Schema @($exe, $repo, $script:XiaohuBrand) {
        param($res, $err)
        if ($err -or -not $res -or -not $res.Ok) {
            $why = if ($err) { $err } elseif ($res -and $res.Error) { $res.Error } else { 'Could not load F1 settings definition.' }
            Show-F1Unavailable $why
            return
        }
        try {
            $script:F1Schema = ConvertFrom-F1SchemaJson ([string]$res.Json)
            $entries = Read-SettingsFile (Get-SettingsPath)
            Build-F1SettingsUi $entries
            $script:SetStamp = ''
            Update-SettingsUi
        } catch {
            Show-F1Unavailable "Invalid settings-schema JSON: $($_.Exception.Message)"
        }
    }
}

function Update-SettingsUi([switch]$IfChanged) {
    $path = Get-SettingsPath
    $stamp = Get-FileStamp $path
    if ($IfChanged -and $stamp -eq $script:SetStamp) { return }
    $info = @{}
    $entries = Read-SettingsFile $path $info
    $script:SetStamp = $stamp
    $ui.SetPath.Text = $path
    if ($script:F1Schema) { Sync-F1ControlsFromEntries $entries }
    $t = New-Object Data.DataTable
    foreach ($c in 'Raw', 'Name', 'Shown', 'Kind', 'Note') { [void]$t.Columns.Add($c) }
    $settings = @($entries | Where-Object { $_.Kind -eq 'setting' })
    $last = @{}
    for ($i = 0; $i -lt $settings.Count; $i++) { $last[$settings[$i].Name.ToUpperInvariant()] = $i }
    for ($i = 0; $i -lt $settings.Count; $i++) {
        $e = $settings[$i]
        $note = ''
        if ($last[$e.Name.ToUpperInvariant()] -ne $i) { $note = 'a later line of this name wins over this one' }
        elseif ($e.Name -cne $e.Name.ToUpperInvariant()) { $note = 'small letters: change it to put it in capitals' }
        $kind = if ($script:ManagedKeys.Contains($e.Name) -or $e.Name -like 'VICTORY_MENU_*') { 'F1 MENU' } else { 'SWITCH' }
        $shown = if ($e.Value -eq '') { '(empty: back to the default)' } else { $e.Value }
        [void]$t.Rows.Add($e.Raw, $e.Name, $shown, $kind, $note)
    }
    $ui.SetList.ItemsSource = $t.DefaultView
    $ui.SetEmpty.Visibility = if ($settings.Count) { 'Collapsed' } else { 'Visible' }
    $others = @($entries | Where-Object { $_.Kind -eq 'text' -and $_.Raw.Trim() }).Count
    $ui.SetCount.Text = "$($settings.Count) setting line(s)$(if ($others) { "; $others other line(s) (comments) kept as they are" })"
    $ui.SetFileState.Text = if (-not $info.Exists) { 'No file in this folder yet: choices made earlier in the F1 menu still count. Changing a setting makes the file here.' }
    elseif ($info.Bom) { 'Saved with a byte-order mark (Notepad''s "UTF-8 with BOM"): the next change here writes it as plain UTF-8.' }
    else { 'Plain UTF-8, as the game and the F1 menu read it.' }
    $ui.SetRemove.IsEnabled = $false
    $stray = if ($script:SettingsFileOverride) { @() } else { @(Find-StraySettings $script:SettingsDir) }
    $script:Stray = $stray
    if ($stray.Count) {
        $names = ($stray | ForEach-Object { $_.Substring($script:SettingsDir.Length).TrimStart('\') }) -join ', '
        $ui.StrayText.Text = "Found $names here. The game never reads that file: it reads only $SettingsName in this folder. Move its lines into $SettingsName (it is renamed afterwards so it is not taken twice)."
        $ui.StrayBox.Visibility = 'Visible'
    } else { $ui.StrayBox.Visibility = 'Collapsed' }
}

# A change: the file read again (the F1 menu may have saved since), changed, written, shown.
function Invoke-SettingsChange([scriptblock]$Change) {
    $path = Get-SettingsPath
    try {
        $entries = Read-SettingsFile $path
        $msg = & $Change $entries
        Write-SettingsFile $path $entries
        Update-SettingsUi
        $ui.SetStatus.Text = "$msg Saved to $path."
        Start-ShaderStatusRefresh
        $script:SettingsSaved = $true
    } catch { $ui.SetStatus.Text = Get-SaveFailureText $_ 'Not saved: '; $script:SettingsSaved = $false }
}

function Show-PasteResult($p, [switch]$Added) {
    $lines = @()
    if ($Added) { $lines += "Added or changed $($p.Good.Count) line(s)." } else { $lines += "$($p.Good.Count) good line(s)." }
    foreach ($g in $p.Good) {
        $v = if ($g.Value -eq '') { '(empty: back to the default)' } else { $g.Value }
        $lines += "  $($g.Name) = $v$(if ($g.Notes.Count) { "   ($($g.Notes -join ', '))" })"
    }
    if ($p.Bad.Count) {
        $lines += "$($p.Bad.Count) line(s) not taken:"
        foreach ($b in $p.Bad) { $lines += "  line $($b.Line): $($b.Why): $($b.Text)" }
    }
    if ($p.Skipped) { $lines += "$($p.Skipped) comment line(s) skipped." }
    $ui.PasteResult.Text = $lines -join "`n"
    $ui.PasteResult.Foreground = if ($p.Bad.Count) { $Brush.warn } else { New-Brush '#B9C0CE' }
}

# ---- Report page ------------------------------------------------------------------------------------------------

function Start-Report([switch]$NoSave) {
    $ui.RepCopy.IsEnabled = $false
    $ui.RepText.Text = ''
    $script:ReportDone = $false
    $ps1 = Join-Path $scripts 'report.ps1'
    if (-not (Test-Path -LiteralPath $ps1)) { $ui.RepStatus.Text = 'scripts\report.ps1 is missing: extract the whole zip again.'; return }
    $ui.RepMake.IsEnabled = $false
    $ui.RepStatus.Text = 'Making the report (a few seconds)...'
    $extra = if ($NoSave) { '-NoSave' } else { '' }
    Start-Background $RunReport @((Get-ReportShell), $ps1, $extra) {
        param($r, $err)
        $ui.RepMake.IsEnabled = $true
        if (-not $r -or $r.Code -ne 0) { $ui.RepStatus.Text = 'The report could not be made.'; return }
        $text = (("$($r.Out)" -split "`r?`n") | Where-Object { $_ -notmatch '^#< CLIXML' }) -join "`r`n"
        $ui.RepText.Text = $text.TrimEnd()
        $ui.RepCopy.IsEnabled = [bool]$text.Trim()
        $ui.RepStatus.Text = if ($text -match 'Also on the clipboard') { 'Done: saved as victory-report.txt and on the clipboard.' } elseif ($text.Trim()) { 'Done.' } else { 'The report came back empty.' }
        $script:ReportDone = $ui.RepCopy.IsEnabled
    }
}

# ---- Playing ----------------------------------------------------------------------------------------------------

$script:GameCmd = $null; $script:GameSeen = $false; $script:IdleSince = $null; $script:Minimized = $false
$script:CloseWhilePlaying = $true; $script:CloseOnLaunch = $true; $script:CloseWhilePlayingSyncing = $false
$GameTimer = New-Object Windows.Threading.DispatcherTimer
$GameTimer.Interval = [TimeSpan]::FromSeconds(1)

function Sync-CloseWhilePlayingChk {
    if (-not $ui.CloseOnPlayChk) { return }
    $script:CloseWhilePlaying = Get-SavedCloseWhilePlaying $script:SettingsDir
    $script:CloseWhilePlayingSyncing = $true
    $ui.CloseOnPlayChk.IsChecked = [bool]$script:CloseWhilePlaying
    $ui.CloseOnPlayChk.Content = if ($script:CloseWhilePlaying) { 'On' } else { 'Off' }
    $script:CloseWhilePlayingSyncing = $false
}

function Show-LastRunSummary($Summary) {
    $script:LastRunSummary = $Summary
    Update-GlanceStrip
    if (-not $ui.LastRunCard) { return }
    if (-not $Summary -or -not $Summary.HasRun) {
        $ui.LastRunCard.Visibility = 'Collapsed'
        return
    }
    $ui.LastRunTitle.Text = [string]$Summary.Title
    if ($Summary.Detail) {
        $ui.LastRunDetail.Text = [string]$Summary.Detail
        $ui.LastRunDetail.Visibility = 'Visible'
    } else {
        $ui.LastRunDetail.Text = ''
        $ui.LastRunDetail.Visibility = 'Collapsed'
    }
    if ($Summary.Kind -eq 'crash') {
        $ui.LastRunCard.Background = $Brush.warnBg
        $ui.LastRunCard.BorderBrush = $Brush.warnBd
        $ui.LastRunDot.Fill = $Brush.bad
        $ui.LastRunTitle.Foreground = $Brush.warnText
    } elseif ($Summary.Kind -eq 'ok') {
        $ui.LastRunCard.Background = $Brush.okBg
        $ui.LastRunCard.BorderBrush = $Brush.okBd
        $ui.LastRunDot.Fill = $Brush.ok
        $ui.LastRunTitle.Foreground = $Brush.text
    } else {
        $ui.LastRunCard.Background = $Brush.cardBg
        $ui.LastRunCard.BorderBrush = $Brush.cardBd
        $ui.LastRunDot.Fill = $Brush.none
        $ui.LastRunTitle.Foreground = $Brush.text
    }
    $ui.LastRunCard.Visibility = 'Visible'
}

function Update-LastRunBanner {
    if ($Snapshot) {
        if ($SnapshotLog -and $SnapshotLog -ine 'none') {
            Show-LastRunSummary (Read-LastRunSummary -ExplicitLogPath $SnapshotLog)
        } else {
            Show-LastRunSummary $null
        }
        return
    }
    if ($SelfTest) {
        Show-LastRunSummary $null
        return
    }
    try {
        $sum = Read-LastRunSummary -LocalAppData $env:LOCALAPPDATA -CheckEnvLog
        Show-LastRunSummary $sum
    } catch {
        Show-LastRunSummary $null
    }
}

$script:PreloadCmd = $null; $script:PreloadStampBefore = ''; $script:PreloadRefreshed = $false
$PreloadTimer = New-Object Windows.Threading.DispatcherTimer
$PreloadTimer.Interval = [TimeSpan]::FromSeconds(2)

function Set-LaunchButtonsEnabled([bool]$Enabled) {
    $ui.PlayBtn.IsEnabled = $Enabled
    $ui.NeuralBtn.IsEnabled = $Enabled
    $ui.DriverPlayAnywayBtn.IsEnabled = $Enabled
    if ($ui.PlayPrepareBtn) { $ui.PlayPrepareBtn.IsEnabled = $Enabled }
    $ui.PreloadBtn.IsEnabled = $Enabled
    $ui.SetPreloadBtn.IsEnabled = $Enabled
}

function Set-GameState([string]$State, [string]$Text) {
    $ui.GameDot.Fill = $Brush[$State]; $ui.GameState.Text = $Text
}

function Start-Preload {
    if ($script:PreloadCmd -and -not $script:PreloadCmd.HasExited) { Set-Status 'Shader preload is already running (see the console window).'; return }
    if (@(Get-GameProcesses -IncludeBuilds).Count) { Set-Status 'The game or a preload is already running. Close it first.'; return }
    $c = Get-PlayCommand $script:Mode -Preload
    if (-not (Test-Path -LiteralPath $c.Path)) { Set-Status "$($c.File) is not in this folder. Extract the WHOLE zip, then start Xiaohu-Launcher.cmd from the extracted folder."; return }
    $pf = if ($script:ShaderStatus -and $script:ShaderStatus.PreloadedFile) { [string]$script:ShaderStatus.PreloadedFile } else { '' }
    $script:PreloadStampBefore = if ($pf) { Get-FileStamp $pf } else { '' }
    $script:PreloadRefreshed = $false
    try {
        $script:PreloadCmd = Start-CmdWindow $c.Arguments $repo
    } catch { Set-Status "Could not start shader preload ($($c.File)): $($_.Exception.Message)"; return }
    Set-LaunchButtonsEnabled $false
    Set-GameState 'warn' 'Preloading shaders (see the console window)'
    Set-Status 'Preloading shaders in a console window. The Shader Cache badge refreshes automatically when done.'
    $PreloadTimer.Start()
}

$PreloadTimer.Add_Tick({
        try {
            $pf = if ($script:ShaderStatus -and $script:ShaderStatus.PreloadedFile) { [string]$script:ShaderStatus.PreloadedFile } else { '' }
            if ($pf) {
                $nowStamp = Get-FileStamp $pf
                if ($nowStamp -ne $script:PreloadStampBefore) {
                    $script:PreloadStampBefore = $nowStamp
                    $script:PreloadRefreshed = $true
                    Start-ShaderStatusRefresh
                }
            }
            $cmdAlive = $script:PreloadCmd -and -not $script:PreloadCmd.HasExited
            $vic = @(Get-GameProcesses -IncludeBuilds)
            if ($vic.Count) { Set-GameState 'warn' 'Preloading shaders (compiling...)'; return }
            if ($cmdAlive) {
                if (-not $script:PreloadRefreshed) {
                    $script:PreloadRefreshed = $true
                    Start-ShaderStatusRefresh
                }
                Set-GameState 'ok' 'Preload finished (close console window to continue)'
                return
            }
            $PreloadTimer.Stop()
            $script:PreloadCmd = $null
            Set-LaunchButtonsEnabled $true
            Set-GameState 'none' 'Game not running'
            Start-ShaderStatusRefresh
            Set-Status 'Shader preload finished. Shader cache status refreshed.'
        } catch { Set-Status "Watching shader preload: $($_.Exception.Message)" }
    })

$script:PrebuildPrefSyncing = $false
function Sync-PrebuildPrefCombo {
    if (-not $ui.PrebuildPrefCombo) { return }
    $saved = if (Get-Command Get-SavedPrebuildChoice -ErrorAction SilentlyContinue) { Get-SavedPrebuildChoice $script:SettingsDir } else { 'ask' }
    $script:PrebuildPrefSyncing = $true
    try {
        for ($i = 0; $i -lt $ui.PrebuildPrefCombo.Items.Count; $i++) {
            $it = $ui.PrebuildPrefCombo.Items[$i]
            if ([string]$it.Tag -eq $saved) { $ui.PrebuildPrefCombo.SelectedIndex = $i; break }
        }
    } finally {
        $script:PrebuildPrefSyncing = $false
    }
}

$script:PbProc = $null
$script:PbCancelFile = ''
$script:PbPendingChoice = 'common'
$script:PbStandalone = $false
$script:PbLines = New-Object 'System.Collections.Concurrent.ConcurrentQueue[string]'
$script:PbCancelSent = $false
$script:PbStartedAt = $null
$script:PbLastTotal = 0
$script:PbLastDone = 0
$script:PbLastRate = 0.0
$script:PbLastEtaSec = -1
$script:PbLastError = ''
$script:PbTail = New-Object 'System.Collections.Generic.Queue[string]'
$script:PbExeDir = ''
$script:PbLogger = $null
$PbTimer = New-Object Windows.Threading.DispatcherTimer
$PbTimer.Interval = [TimeSpan]::FromMilliseconds(250)

function Hide-PrebuildOverlay {
    $ui.PrebuildOverlay.Visibility = 'Collapsed'
    $ui.PrebuildChoicePanel.Visibility = 'Visible'
    if ($ui.PrebuildPreparePanel) { $ui.PrebuildPreparePanel.Visibility = 'Collapsed' }
    $ui.PrebuildProgressPanel.Visibility = 'Collapsed'
}

function Show-PrepareShadersDialog {
    if ($script:PreloadCmd -and -not $script:PreloadCmd.HasExited) { Set-Status 'Shader preparation is already running.'; return }
    if ($script:PbProc -and -not $script:PbProc.HasExited) { Set-Status 'Shader preparation is already running.'; return }
    if (@(Get-GameProcesses -IncludeBuilds).Count) { Set-Status 'The game or a shader build is already running. Close it first.'; return }

    $st = $script:ShaderStatus
    $threads = [Environment]::ProcessorCount
    $ramMB = if ($script:Readings -and $script:Readings.RamMB) { [int64]$script:Readings.RamMB } else { [int64]0 }
    if ($ramMB -le 0) {
        try { $ramMB = [int64]((Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 2 -ErrorAction Stop).TotalPhysicalMemory / 1MB) } catch { }
    }
    $ramGB = if ($ramMB -gt 0) { [Math]::Round($ramMB / 1024.0, 0) } else { 0 }
    $alreadyCached = 0
    $drvChanged = [bool]($st -and $st.DriverChanged)
    if (-not $drvChanged -and $st) {
        if ($null -ne $st.WarmCount -and [int]$st.WarmCount -gt 0) { $alreadyCached = [int]$st.WarmCount }
        elseif ($null -ne $st.V3Blobs -and [int]$st.V3Blobs -gt 0) { $alreadyCached = [int]$st.V3Blobs }
    }

    $est = if (Get-Command Get-ArchivePrepareEstimate -ErrorAction SilentlyContinue) {
        Get-ArchivePrepareEstimate -LogicalThreads $threads -RamMB $ramMB -AlreadyCached $alreadyCached
    } else {
        @{ Workers = [Math]::Min(12, [Math]::Max(1, $threads)); Target = 8600; Cached = $alreadyCached; Remaining = [Math]::Max(0, 8600 - $alreadyCached); Text = 'about 8-10 minutes' }
    }
    $cacheDir = if ($st -and $st.CacheDir) { [string]$st.CacheDir } else { Join-Path $env:LOCALAPPDATA 'victory\cache' }
    $sMap = @{}
    $sp = Get-SettingsPath
    if ($sp -and (Test-Path -LiteralPath $sp -PathType Leaf) -and (Get-Command Read-VictorySettingsMap -ErrorAction SilentlyContinue)) {
        $rm = Read-VictorySettingsMap $sp
        if ($rm) { foreach ($k in $rm.Keys) { $sMap[[string]$k] = [string]$rm[$k] } }
    }
    $disk = if (Get-Command Get-DriverShaderCacheDriveInfo -ErrorAction SilentlyContinue) {
        Get-DriverShaderCacheDriveInfo -CacheDir $cacheDir -SettingsMap $sMap
    } else {
        @{ Summary = 'C: (needs about 2.5-4.0 GB for driver + Xiaohu shader caches)'; Warning = ''; TooLow = '' }
    }

    $cachedNote = if ($drvChanged) { 'GPU driver changed -- rebuilding' } elseif ($alreadyCached -gt 0) { "$($alreadyCached.ToString('N0')) already cached; resuming" } else { 'cold cache' }
    $ui.PrepEstTime.Text = "$($est.Text) (~$($est.Target.ToString('N0')) common shaders; $cachedNote)"
    $ui.PrepDiskSpace.Text = [string]$disk.Summary
    $ui.PrepRamCap.Text = if ($ramGB -gt 0) {
        "Uses $($est.Workers) worker threads (capped to stay under ~half of $ramGB GB RAM, below-normal priority)."
    } else {
        "Uses $($est.Workers) worker threads (capped by physical RAM, below-normal priority)."
    }

    $warnText = if ($disk.TooLow) { [string]$disk.TooLow } elseif ($disk.Warning) { [string]$disk.Warning } else { '' }
    if ($warnText) {
        $ui.PrepDiskWarnText.Text = $warnText
        $ui.PrepDiskWarnBox.Visibility = 'Visible'
    } else {
        $ui.PrepDiskWarnText.Text = ''
        $ui.PrepDiskWarnBox.Visibility = 'Collapsed'
    }
    $ui.PrepStartBtn.IsEnabled = (-not [bool]$disk.TooLow)

    $ui.PrebuildChoicePanel.Visibility = 'Collapsed'
    $ui.PrebuildProgressPanel.Visibility = 'Collapsed'
    $ui.PrebuildPreparePanel.Visibility = 'Visible'
    $ui.PrebuildOverlay.Visibility = 'Visible'
}

# What the game will be started with, as far as it names shaders (launch-checks.ps1), for both builds of this window.
function Set-OverlayShaderEnv([Diagnostics.ProcessStartInfo]$Psi, [string]$SettingsPath) {
    if (-not (Get-Command Set-ShaderKeyEnv -ErrorAction SilentlyContinue)) { return }
    Set-ShaderKeyEnv $Psi $SettingsPath $repo -Ram16:($script:Mode -eq '16') -GpuName (Get-ReadGpuName)
}

# Why no shader build can run on this PC, as play-foxhound.ps1 asks before it starts one: '' to go on. From what This PC
# has read already, so nothing waits.
function Get-OverlayStop([string]$Exe) {
    if (-not (Get-Command Get-StartText -ErrorAction SilentlyContinue)) { return '' }
    if ($script:Readings -and $script:Readings.Avx2 -eq 'no') { return (Get-StartText 'no_avx2') }
    return (Get-MissingRuntimeLine (Split-Path -Parent $Exe))
}

# A shader build that did not start or did not end well: the status line is one line high, so the text has a box too.
function Show-PrepareFailure([string]$Text) {
    Set-Status ($Text -replace '\s*\r?\n\s*', ' ')
    if ($SelfTest -or $Snapshot -or $CloseAfter) { return }
    [void][System.Windows.MessageBox]::Show($window, $Text, $script:LauncherTitle, 'OK', 'Warning')
}

# The command line of "Prepare shaders now". A backslash at the end of the folder (a game at E:\, or one typed into
# game_dir.txt) is doubled: alone before the quote it makes the quote, and the rest of the line, part of the folder's name.
function Get-PrepareArguments([string]$GameDir, [string]$CancelFile) {
    "preload `"$($GameDir -replace '(\\+)$', '$1$1')`" --used --cancel-file `"$CancelFile`""
}

function Start-PrepareShadersOverlay {
    $exe = Resolve-VictoryBinary
    $gameDir = if ($script:Readings -and $script:Readings.GameDir) { [string]$script:Readings.GameDir } else { '' }
    if (-not $gameDir) {
        $gdFile = Join-Path $repo 'game_dir.txt'
        if (Test-Path -LiteralPath $gdFile -PathType Leaf) {
            $first = Get-Content -LiteralPath $gdFile -Encoding UTF8 -TotalCount 1 -ErrorAction SilentlyContinue
            if ($first) { $gameDir = "$first".Trim().Trim('"') }
        }
    }
    if (-not $exe -or -not (Test-Path -LiteralPath $exe -PathType Leaf) -or -not $gameDir -or -not (Test-Path -LiteralPath (Join-Path $gameDir 'shaders.rpf') -PathType Leaf)) {
        Hide-PrebuildOverlay
        $prepCmd = Join-Path $repo 'PREPARE-SHADERS.cmd'
        if (Test-Path -LiteralPath $prepCmd -PathType Leaf) {
            try {
                $script:PreloadCmd = Start-CmdWindow "/c `"`"$prepCmd`" $(if ($script:Mode -eq '16') { '16' } else { '-NoRam16' })`"" $repo
                Set-LaunchButtonsEnabled $false
                Set-GameState 'warn' 'Preparing shaders (see the console window)'
                Set-Status 'Opened PREPARE-SHADERS.cmd in a console window (optional; does not start the game).'
                $PreloadTimer.Start()
            } catch { Set-Status "Could not start PREPARE-SHADERS.cmd: $($_.Exception.Message)" }
        } else {
            Set-Status 'Could not locate victory.exe or game folder (shaders.rpf). Set your game folder in This PC first.'
        }
        return
    }

    $stop = Get-OverlayStop $exe
    if ($stop) { Hide-PrebuildOverlay; Show-PrepareFailure $stop; return }

    $st = $script:ShaderStatus
    $script:PbStandalone = $true
    $script:PbPendingChoice = 'common'
    $script:PbCancelSent = $false
    $script:PbTier1Ready = $false
    $script:PbLaunchOnCancel = $false
    $script:PbStartedAt = Get-Date
    $script:PbLastTotal = 0
    $script:PbLastDone = 0
    $script:PbLastRate = 0.0
    $script:PbLastEtaSec = -1
    $script:PbLastError = ''
    $script:PbTail.Clear()
    $script:PbExeDir = Split-Path -Parent $exe
    $dummy = ''
    while ($script:PbLines.TryDequeue([ref]$dummy)) { }

    $tmpDir = if ($st -and $st.CacheDir) { Join-Path $st.CacheDir 'pipelines' } else { [IO.Path]::GetTempPath() }
    try { New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null } catch { }
    $script:PbCancelFile = Join-Path $tmpDir ('preload-cancel-' + $PID + '-' + [guid]::NewGuid().ToString('N').Substring(0, 8) + '.flag')
    Remove-Item -LiteralPath $script:PbCancelFile -Force -ErrorAction SilentlyContinue

    $argStr = Get-PrepareArguments $gameDir $script:PbCancelFile
    $pbDir = $repo
    $pbStable = if (Get-Command Test-StablePathEnabled -ErrorAction SilentlyContinue) { Test-StablePathEnabled -Repo $repo } else { "$($env:XIAOHU_STABLE_PATH)".Trim() -match '^(?i)(1|on|true|yes)$' }
    if ($pbStable -and (Get-Command Get-StableExe -ErrorAction SilentlyContinue)) {
        $viaLink = Get-StableExe $exe $repo
        if ($viaLink -and ($viaLink -ine $exe)) { $exe = $viaLink; $pbDir = Get-StableRepo $repo }
    }
    $psi = New-Object Diagnostics.ProcessStartInfo($exe, $argStr)
    $psi.WorkingDirectory = $pbDir
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = New-Object Text.UTF8Encoding($false)
    $psi.StandardErrorEncoding = $psi.StandardOutputEncoding
    $settingsPath = Get-SettingsPath
    if ($settingsPath) { $psi.EnvironmentVariables['VICTORY_MENU_FILE'] = $settingsPath }
    if ($st -and $st.CacheDir) {
        $psi.EnvironmentVariables['XIAOHU_CACHE_DIR'] = [string]$st.CacheDir
        $psi.EnvironmentVariables['VICTORY_CACHE_DIR'] = [string]$st.CacheDir
    }
    $psi.EnvironmentVariables['XIAOHU_GAME_DIR'] = $gameDir
    $psi.EnvironmentVariables['VICTORY_GAME_DIR'] = $gameDir
    $psi.EnvironmentVariables['XIAOHU_ARCHIVE_PRECOMPILE'] = '1'
    $psi.EnvironmentVariables['XIAOHU_FIRST_USE_MANIFEST'] = '1'
    $psi.EnvironmentVariables['XIAOHU_PRELOAD_USED'] = '1'
    $psi.EnvironmentVariables['VICTORY_PRELOAD_USED'] = '1'
    Set-OverlayShaderEnv $psi $settingsPath

    try {
        $proc = New-Object Diagnostics.Process
        $proc.StartInfo = $psi
        [void]$proc.Start()
        $script:PbProc = $proc
        $script:PbReads = Start-ProcessLineReads $proc
    } catch {
        $script:PbStandalone = $false
        Hide-PrebuildOverlay
        Show-PrepareFailure "Could not start shader preparation: $($_.Exception.Message)"
        return
    }

    $script:PbLogger = $null
    try {
        if (Get-Command New-ShaderBuildLogger -ErrorAction SilentlyContinue) {
            $pbLogsDir = if (Get-Command Get-XiaohuLogsDir -ErrorAction SilentlyContinue) { Get-XiaohuLogsDir } else { Join-Path $env:LOCALAPPDATA 'victory\logs' }
            $pbVer = if (Get-Command Get-XiaohuBadgeText -ErrorAction SilentlyContinue) { Get-XiaohuBadgeText $repo } else { $script:XiaohuBrand }
            $pbResumed = [bool]($st -and (-not $st.DriverChanged) -and [int]$st.WarmCount -gt 0)
            $pbResumedFrom = if ($pbResumed) { [int]$st.WarmCount } else { 0 }
            $pbResumedTotal = if ($st -and [int]$st.ListedTotal -gt 0) { [int]$st.ListedTotal } else { 8600 }
            $script:PbLogger = New-ShaderBuildLogger -LogsDir $pbLogsDir -Scope 'common' -Threads ([Environment]::ProcessorCount) -Version $pbVer -Resumed $pbResumed -ResumedFrom $pbResumedFrom -ResumedTotal $pbResumedTotal -StartedAt $script:PbStartedAt
        }
    } catch { $script:PbLogger = $null }

    $ui.PbProgTitle.Text = 'Preparing shaders (optional)...'
    $ui.PbProgSub.Text = 'Running at below-normal priority (capped under ~half of RAM). Does not start the game when done.'
    $ui.PbProgBar.Value = 0
    $script:PbTranslateSeen = $false
    $ui.PbProgCount.Text = 'Starting...'
    $ui.PbProgRate.Text = '--'
    $ui.PbProgEta.Text = 'Estimating...'
    $ui.PbProgDetail.Text = 'Scanning shaders.rpf and preparing common shader list...'
    $ui.PbProgWarnBox.Visibility = 'Collapsed'
    $ui.PbProgWarnText.Text = ''
    $ui.PbProgPlayBtn.Visibility = 'Collapsed'
    $ui.PbProgPlayBtn.IsEnabled = $false
    $ui.PbProgCancelBtn.Content = 'Cancel (keep progress)'
    $ui.PbProgCancelBtn.IsEnabled = $true
    $ui.PrebuildChoicePanel.Visibility = 'Collapsed'
    $ui.PrebuildPreparePanel.Visibility = 'Collapsed'
    $ui.PrebuildProgressPanel.Visibility = 'Visible'
    $ui.PrebuildOverlay.Visibility = 'Visible'
    Set-LaunchButtonsEnabled $false
    Set-GameState 'warn' 'Preparing shaders...'
    Set-Status 'Preparing common shaders ahead of time (optional; does not start the game)...'
    $PbTimer.Start()
}

function Show-PrebuildChoiceDialog($Decision, $StatusObj) {
    $threads = [Environment]::ProcessorCount
    $cacheDir = if ($StatusObj -and $StatusObj.CacheDir) { [string]$StatusObj.CacheDir } else { '' }
    $hasShaders = $cacheDir -and (Test-Path -LiteralPath (Join-Path $cacheDir 'shaders') -PathType Container) -and (@(Get-ChildItem -LiteralPath (Join-Path $cacheDir 'shaders') -Directory -ErrorAction SilentlyContinue).Count -gt 0)
    $remAll = if ($Decision -and $null -ne $Decision.RemainingAll) { [int]$Decision.RemainingAll } else { 0 }
    $remCom = if ($Decision -and $null -ne $Decision.RemainingCommon) { [int]$Decision.RemainingCommon } else { 0 }
    $allEst = Get-PrebuildTimeEstimate -LogicalThreads $threads -RemainingPipelines $remAll -UsedOnly:$false -HasTranslatedShaders:$hasShaders
    $comEst = Get-PrebuildTimeEstimate -LogicalThreads $threads -RemainingPipelines $remCom -UsedOnly:$true -HasTranslatedShaders:$hasShaders
    $txt = Get-PrebuildOptionTexts $allEst $comEst

    $ui.PbReason.Text = if ($Decision -and $Decision.Reason) { [string]$Decision.Reason } else { 'Shaders are not fully built yet for this GPU, driver, and version.' }
    $ui.PbOptAllTitle.Text = [string]$txt.AllTitle
    $ui.PbOptAllDesc.Text = [string]$txt.AllDesc
    $ui.PbOptCommonTitle.Text = [string]$txt.CommonTitle
    $ui.PbOptCommonDesc.Text = [string]$txt.CommonDesc
    $ui.PbOptNowTitle.Text = [string]$txt.NowTitle
    $ui.PbOptNowDesc.Text = [string]$txt.NowDesc

    $cFree = if ($StatusObj -and $null -ne $StatusObj.CacheFreeMB) { [int64]$StatusObj.CacheFreeMB } else { [int64]0 }
    $dFree = if ($StatusObj -and $null -ne $StatusObj.DriverCacheFreeMB) { [int64]$StatusObj.DriverCacheFreeMB } else { [int64]0 }
    $dw = Get-PrebuildDiskWarning $cFree $dFree $false
    if ($dw) {
        $ui.PbDiskWarnText.Text = $dw
        $ui.PbDiskWarnBox.Visibility = 'Visible'
    } else {
        $ui.PbDiskWarnText.Text = ''
        $ui.PbDiskWarnBox.Visibility = 'Collapsed'
    }

    $ui.PbOptCommon.IsChecked = $true
    $ui.PbRememberChk.IsChecked = $false
    $ui.PrebuildChoicePanel.Visibility = 'Visible'
    $ui.PrebuildProgressPanel.Visibility = 'Collapsed'
    $ui.PrebuildOverlay.Visibility = 'Visible'
}

function Invoke-LauncherUiPump {
    try {
        if ($window -and $window.Dispatcher) {
            $window.Dispatcher.Invoke(
                [Action]{},
                [System.Windows.Threading.DispatcherPriority]::Background
            )
        }
    } catch { }
}

# Checks running game processes before starting. Never terminates a game that is
# still starting up or has an XGameSave commit in flight: waits briefly for normal
# exit and waits for any active save commit to finish before asking, logging every decision.
function Confirm-ClearLeftoverGameProcesses {
    if ($script:LeftoverCheckActive) { return $false }
    $running = @(Get-GameProcesses)
    if ($running.Count -eq 0) { return $true }
    $savesDir = ''
    try { $savesDir = [string](Get-SavePaths).SavesDir } catch { $savesDir = '' }
    $split = Resolve-RunningGameProcesses -Processes $running -RepoRoot $repo
    $saving = Test-SaveCommitInFlight -SavesDir $savesDir
    $dec = Get-LeftoverGameDecision -Split $split -SaveInFlight $saving

    if ($dec.Action -eq 'allow') {
        [void](Write-LeftoverDecisionLog -Decision 'allow' -Detail $dec.Reason)
        return $true
    }
    if ($dec.Action -eq 'block-windowed') {
        [void](Write-LeftoverDecisionLog -Decision 'block-windowed' -Detail $dec.Reason -SaveInFlight $saving)
        Set-Status 'The game is already running. Close it first.'
        return $false
    }
    if ($dec.Action -eq 'block-starting') {
        [void](Write-LeftoverDecisionLog -Decision 'block-starting' -Detail $dec.Reason -SaveInFlight $saving)
        Set-Status 'The game is still starting up. Wait a moment for its window to appear.'
        return $false
    }
    if ($dec.Action -eq 'block-other') {
        [void](Write-LeftoverDecisionLog -Decision 'block-other' -Detail $dec.Reason -SaveInFlight $saving)
        Set-Status 'A background game process from another folder is still running. Close it first.'
        return $false
    }

    $script:LeftoverCheckActive = $true
    Set-LaunchButtonsEnabled $false
    $pump = { Invoke-LauncherUiPump }
    try {
        # Brief grace re-poll (2 s) so a game that just closed finishes exit cleanup on its own.
        [void](Write-LeftoverDecisionLog -Decision 'grace-wait' -Detail 're-polling local windowless process before prompting' -ProcessIds $dec.LocalPids -SaveInFlight $saving)
        Set-Status 'Waiting for previous game process to finish closing...'
        Invoke-LauncherUiPump
        $graceUntil = (Get-Date).AddMilliseconds(2000)
        while ((Get-Date) -lt $graceUntil) {
            Wait-LeftoverPollSlice -Milliseconds 250 -SliceMs 50 -Pump $pump
            if ($window -and -not $window.IsLoaded) { return $false }
            $running = @(Get-GameProcesses)
            if ($running.Count -eq 0) {
                [void](Write-LeftoverDecisionLog -Decision 'allow' -Detail 'local process exited cleanly during grace wait')
                return $true
            }
            $split = Resolve-RunningGameProcesses -Processes $running -RepoRoot $repo
            $saving = Test-SaveCommitInFlight -SavesDir $savesDir
            $dec = Get-LeftoverGameDecision -Split $split -SaveInFlight $saving
            if ($dec.Action -eq 'allow') {
                [void](Write-LeftoverDecisionLog -Decision 'allow' -Detail 'local process exited cleanly during grace wait')
                return $true
            }
            if ($dec.Action -eq 'block-windowed' -or $dec.Action -eq 'block-starting' -or $dec.Action -eq 'block-other') { break }
        }

        # If an XGameSave commit is in flight, wait for it to finish before ever asking to close.
        if ($dec.Action -eq 'wait-save') {
            [void](Write-LeftoverDecisionLog -Decision 'wait-save' -Detail $dec.Reason -ProcessIds $dec.LocalPids -SaveInFlight $true)
            Set-Status 'Game is finishing a save; waiting for the save to complete...'
            Invoke-LauncherUiPump
            $saveUntil = (Get-Date).AddSeconds(30)
            while ((Get-Date) -lt $saveUntil -and $dec.Action -eq 'wait-save') {
                Wait-LeftoverPollSlice -Milliseconds 250 -SliceMs 50 -Pump $pump
                if ($window -and -not $window.IsLoaded) { return $false }
                $running = @(Get-GameProcesses)
                if ($running.Count -eq 0) {
                    [void](Write-LeftoverDecisionLog -Decision 'allow' -Detail 'process exited cleanly after save finished')
                    return $true
                }
                $split = Resolve-RunningGameProcesses -Processes $running -RepoRoot $repo
                $saving = Test-SaveCommitInFlight -SavesDir $savesDir
                $dec = Get-LeftoverGameDecision -Split $split -SaveInFlight $saving
            }
            if ($dec.Action -eq 'wait-save') {
                [void](Write-LeftoverDecisionLog -Decision 'block-saving' -Detail 'XGameSave commit still in flight after wait; refusing to terminate' -ProcessIds $dec.LocalPids -SaveInFlight $true)
                Set-Status 'The game is still writing a save. Wait for it to finish before starting again.'
                return $false
            }
            [void](Write-LeftoverDecisionLog -Decision 'save-finished' -Detail "save completed; next action=$($dec.Action)" -ProcessIds $dec.LocalPids -SaveInFlight $saving)
        }
    } finally {
        $script:LeftoverCheckActive = $false
        Set-LaunchButtonsEnabled $true
    }

    if ($dec.Action -eq 'allow') {
        [void](Write-LeftoverDecisionLog -Decision 'allow' -Detail $dec.Reason)
        return $true
    }
    if ($dec.Action -eq 'block-windowed') {
        [void](Write-LeftoverDecisionLog -Decision 'block-windowed' -Detail $dec.Reason -SaveInFlight $saving)
        Set-Status 'The game is already running. Close it first.'
        return $false
    }
    if ($dec.Action -eq 'block-starting') {
        [void](Write-LeftoverDecisionLog -Decision 'block-starting' -Detail $dec.Reason -SaveInFlight $saving)
        Set-Status 'The game is still starting up. Wait a moment for its window to appear.'
        return $false
    }
    if ($dec.Action -eq 'block-other') {
        [void](Write-LeftoverDecisionLog -Decision 'block-other' -Detail $dec.Reason -SaveInFlight $saving)
        Set-Status 'A background game process from another folder is still running. Close it first.'
        return $false
    }

    $pids = @($dec.LocalPids)
    [void](Write-LeftoverDecisionLog -Decision 'prompt-leftover' -Detail $dec.Reason -ProcessIds $pids -SaveInFlight $false)
    $msg = "A previous game process (victory.exe) from this folder is still running in the background with no window and may hold game files open.`n`nNote: if the game just started or just closed, force-closing it could interrupt an in-progress save.`n`nClose it now and start the game?"
    $answer = [System.Windows.MessageBox]::Show($window, $msg, 'Leftover game process', 'YesNo', 'Warning')
    if ($answer -ne 'Yes') {
        [void](Write-LeftoverDecisionLog -Decision 'user-declined' -Detail 'user chose not to close background process' -ProcessIds $pids)
        Set-Status 'The background game process was left running. Close it first.'
        return $false
    }

    # Final safety re-check right before stopping: never kill if a save started, a window appeared, or it exited.
    $running = @(Get-GameProcesses)
    if ($running.Count -eq 0) {
        [void](Write-LeftoverDecisionLog -Decision 'allow' -Detail 'process exited while confirmation dialog was open')
        return $true
    }
    $split = Resolve-RunningGameProcesses -Processes $running -RepoRoot $repo
    $saving = Test-SaveCommitInFlight -SavesDir $savesDir
    $finalDec = Get-LeftoverGameDecision -Split $split -SaveInFlight $saving
    if ($finalDec.Action -ne 'prompt-leftover') {
        [void](Write-LeftoverDecisionLog -Decision "abort-stop-$($finalDec.Action)" -Detail $finalDec.Reason -ProcessIds $finalDec.LocalPids -SaveInFlight $saving)
        if ($finalDec.Action -eq 'allow') { return $true }
        if ($finalDec.Action -eq 'wait-save') {
            Set-Status 'A save started while waiting; cancelled force-close to protect your save.'
        } elseif ($finalDec.Action -eq 'block-starting') {
            Set-Status 'The game is still starting up. Wait a moment for its window to appear.'
        } else {
            Set-Status 'The game is already running. Close it first.'
        }
        return $false
    }

    $pids = @($finalDec.LocalPids)
    $left = @(Stop-LeftoverGameProcesses -ProcessIds $pids -TimeoutMs 5000)
    if ($left.Count -gt 0) {
        [void](Write-LeftoverDecisionLog -Decision 'stop-failed' -Detail 'process remained alive after Stop-LeftoverGameProcesses' -ProcessIds $left)
        Set-Status 'Could not end the leftover victory.exe process. End it in Task Manager or restart Windows.'
        [void][System.Windows.MessageBox]::Show($window, 'Could not close the leftover victory.exe process. End victory.exe in Task Manager or restart Windows, then try again.', 'Could not close process', 'OK', 'Warning')
        return $false
    }
    [void](Write-LeftoverDecisionLog -Decision 'stop-ok' -Detail 'leftover local process ended cleanly' -ProcessIds $pids)
    if ($split.WindowlessOther.Count -gt 0) {
        [void](Write-LeftoverDecisionLog -Decision 'block-other' -Detail 'another folder background process still running after local stop')
        Set-Status 'A background game process from another folder is still running. Close it first.'
        return $false
    }
    return $true
}

# "Play with neural network": the switches of scripts\play-faster.ps1 for this PC, as NAME -> value. What the player set stays.
# Said: what keeps the network from working, in words for the status line; '' where nothing does.
function Get-NeuralSwitches {
    $got = @{ Env = [ordered]@{}; Said = '' }
    $out = Join-Path ([IO.Path]::GetTempPath()) "xiaohu-neural-$PID-$([guid]::NewGuid().ToString('N').Substring(0, 8)).txt"
    try {
        $a = @{ Out = $out; Neural = $true }
        $sp = Get-SettingsPath
        if ($sp -and (Test-Path -LiteralPath $sp)) { $a.Settings = $sp }
        $gpu = "$(Get-ReadGpuName)"
        if ($gpu) { $a.Card = $gpu }
        & (Join-Path $PSScriptRoot 'play-faster.ps1') @a 6>$null
        foreach ($line in [IO.File]::ReadAllLines($out)) {
            $n, $v = $line -split '=', 2
            if ($n -eq '#SAID') { $got.Said = $v } elseif ($n -match '^XIAOHU_[A-Z0-9_]+$') { $got.Env[$n] = $v }
        }
    } finally { Remove-Item -LiteralPath $out -Force -ErrorAction SilentlyContinue }
    return $got
}

function Start-GameNow([switch]$PrebuildHandled, [string]$PrebuildMode = '') {
    $neural = $null
    if ($script:WithNeural) {
        try { $neural = Get-NeuralSwitches } catch { Set-Status "The neural network's switches could not be read ($($_.Exception.Message)). Click PLAY for the usual start."; return }
    }
    $pipeElig = [bool]($script:PipelineLruCapEligibility -and $script:PipelineLruCapEligibility.Eligible)
    $launch = Resolve-LauncherPlayLaunch -SettingsPath (Get-SettingsPath) -Mode $script:Mode -RenderScale $script:RenderScale -FlipCover $script:FlipCover `
        -PipelineLruCap 'off' -PipelineLruCapEligible $pipeElig `
        -ModeChangedInSession ([bool]$script:ModeChangedInSession) `
        -RenderScaleChangedInSession ([bool]$script:RenderScaleChangedInSession) `
        -FlipCoverChangedInSession ([bool]$script:FlipCoverChangedInSession) `
        -PipelineLruCapChangedInSession ([bool]$script:PipelineLruCapChangedInSession)
    $c = $launch.Command
    if (-not (Test-Path -LiteralPath $c.Path)) { Set-Status "$($c.File) is not in this folder. Extract the WHOLE zip, then start Xiaohu-Launcher.cmd from the extracted folder."; return }
    if (-not (Confirm-ClearLeftoverGameProcesses)) { return }
    Save-Mode
    Save-RenderScale
    Save-FlipCover
    Save-PipelineLruCap
    if ($launch.SettingsUpdated) {
        $script:SetStamp = ''
        Update-SettingsUi
    }
    $prevHandled = $env:VICTORY_PREBUILD_HANDLED
    $prevMode = $env:VICTORY_PREBUILD_MODE
    $prevPipes = $env:VICTORY_PREBUILD_PIPELINES
    $pipes = if ($PrebuildHandled -and $script:ShaderStatus) { "$($script:ShaderStatus.PipelinesDir)" } else { '' }
    $prevAdviceShown = $env:VICTORY_DRIVER_ADVICE_SHOWN
    $prevRenderScale = $env:GTA6_RENDER_SCALE
    $prevFlipCover = $env:XIAOHU_FLIP_COVER
    $prevPipeLruCap = $env:XIAOHU_PIPELINE_LRU_CAP
    $prevLaunchedBy = $env:XIAOHU_LAUNCHED_BY
    $prevNeural = @{}
    try {
        if ($neural) { foreach ($n in $neural.Env.Keys) { $prevNeural[$n] = [Environment]::GetEnvironmentVariable($n); [Environment]::SetEnvironmentVariable($n, $neural.Env[$n]) } }
        if ($PrebuildHandled) { $env:VICTORY_PREBUILD_HANDLED = '1' } else { Remove-Item Env:VICTORY_PREBUILD_HANDLED -ErrorAction SilentlyContinue }
        if ($PrebuildMode) { $env:VICTORY_PREBUILD_MODE = $PrebuildMode } else { Remove-Item Env:VICTORY_PREBUILD_MODE -ErrorAction SilentlyContinue }
        if ($pipes) { $env:VICTORY_PREBUILD_PIPELINES = $pipes } else { Remove-Item Env:VICTORY_PREBUILD_PIPELINES -ErrorAction SilentlyContinue }
        $env:VICTORY_DRIVER_ADVICE_SHOWN = '1'
        if ($launch.Env.ContainsKey('GTA6_RENDER_SCALE')) { $env:GTA6_RENDER_SCALE = $launch.Env['GTA6_RENDER_SCALE'] } else { Remove-Item Env:GTA6_RENDER_SCALE -ErrorAction SilentlyContinue }
        $env:XIAOHU_LAUNCHED_BY = 'xiaohu-launcher'
        if ($launch.Env.ContainsKey('XIAOHU_FLIP_COVER')) { $env:XIAOHU_FLIP_COVER = $launch.Env['XIAOHU_FLIP_COVER'] } else { Remove-Item Env:XIAOHU_FLIP_COVER -ErrorAction SilentlyContinue }
        if ($launch.Env.ContainsKey('XIAOHU_PIPELINE_LRU_CAP')) { $env:XIAOHU_PIPELINE_LRU_CAP = $launch.Env['XIAOHU_PIPELINE_LRU_CAP'] } else { Remove-Item Env:XIAOHU_PIPELINE_LRU_CAP -ErrorAction SilentlyContinue }
        $script:GameCmd = Start-CmdWindow $c.Arguments $repo
    } catch {
        Set-Status "Could not start $($c.File): $($_.Exception.Message)"
        return
    } finally {
        foreach ($n in $prevNeural.Keys) { [Environment]::SetEnvironmentVariable($n, $prevNeural[$n]) }
        if ($null -ne $prevHandled) { $env:VICTORY_PREBUILD_HANDLED = $prevHandled } else { Remove-Item Env:VICTORY_PREBUILD_HANDLED -ErrorAction SilentlyContinue }
        if ($null -ne $prevMode) { $env:VICTORY_PREBUILD_MODE = $prevMode } else { Remove-Item Env:VICTORY_PREBUILD_MODE -ErrorAction SilentlyContinue }
        if ($null -ne $prevPipes) { $env:VICTORY_PREBUILD_PIPELINES = $prevPipes } else { Remove-Item Env:VICTORY_PREBUILD_PIPELINES -ErrorAction SilentlyContinue }
        if ($null -ne $prevAdviceShown) { $env:VICTORY_DRIVER_ADVICE_SHOWN = $prevAdviceShown } else { Remove-Item Env:VICTORY_DRIVER_ADVICE_SHOWN -ErrorAction SilentlyContinue }
        if ($null -ne $prevRenderScale) { $env:GTA6_RENDER_SCALE = $prevRenderScale } else { Remove-Item Env:GTA6_RENDER_SCALE -ErrorAction SilentlyContinue }
        if ($null -ne $prevFlipCover) { $env:XIAOHU_FLIP_COVER = $prevFlipCover } else { Remove-Item Env:XIAOHU_FLIP_COVER -ErrorAction SilentlyContinue }
        if ($null -ne $prevPipeLruCap) { $env:XIAOHU_PIPELINE_LRU_CAP = $prevPipeLruCap } else { Remove-Item Env:XIAOHU_PIPELINE_LRU_CAP -ErrorAction SilentlyContinue }
        if ($null -ne $prevLaunchedBy) { $env:XIAOHU_LAUNCHED_BY = $prevLaunchedBy } else { Remove-Item Env:XIAOHU_LAUNCHED_BY -ErrorAction SilentlyContinue }
    }
    $script:GameSeen = $false; $script:IdleSince = $null
    $script:CloseWhilePlaying = Get-SavedCloseWhilePlaying $script:SettingsDir
    $script:CloseOnLaunch = [bool]$script:CloseWhilePlaying
    Set-LaunchButtonsEnabled $false
    Set-GameState 'warn' 'Starting (see the console window)'
    Set-Status "$(if ($neural) { if ($neural.Said) { "$($neural.Said) " } else { 'With the neural network. ' } })Started $($c.File)$(if ($script:Mode -ne '16') { " $($script:Mode)" }). $(if ($script:CloseOnLaunch) { 'The launcher will close once the game window opens.' } else { 'The launcher comes back when the game has ended.' })"
    $script:Minimized = $true
    $window.WindowState = 'Minimized'
    $GameTimer.Start()
}

function Start-PrebuildOverlay([string]$Choice) {
    $exe = Resolve-VictoryBinary
    $st = $script:ShaderStatus
    $hasListed = ($st -and [int]$st.V3Listed -ne 0)
    if (-not $hasListed -and $st -and $st.CacheDir) {
        $hasListed = Test-Path -LiteralPath (Join-Path $(if ($st.PipelinesDir) { $st.PipelinesDir } else { Join-Path $st.CacheDir 'pipelines' }) 'created-pipelines.bin') -PathType Leaf
    }
    if (-not $exe -or -not (Test-Path -LiteralPath $exe -PathType Leaf) -or -not $hasListed) {
        # Brand-new install (no created-pipelines.bin yet) or exe not built yet: pass mode through to play-foxhound.ps1.
        Hide-PrebuildOverlay
        Start-GameNow -PrebuildHandled -PrebuildMode $Choice
        return
    }

    $stop = Get-OverlayStop $exe
    if ($stop) { Hide-PrebuildOverlay; Show-PrepareFailure $stop; return }

    $wantAll = ($Choice -eq 'all')
    $script:PbStandalone = $false
    $script:PbPendingChoice = $Choice
    $script:PbCancelSent = $false
    $script:PbTier1Ready = $false
    $script:PbLaunchOnCancel = $false
    $script:PbStartedAt = Get-Date
    $script:PbLastTotal = 0
    $script:PbLastDone = 0
    $script:PbLastRate = 0.0
    $script:PbLastEtaSec = -1
    $script:PbLastError = ''
    $script:PbTail.Clear()
    $script:PbExeDir = Split-Path -Parent $exe
    $dummy = ''
    while ($script:PbLines.TryDequeue([ref]$dummy)) { }

    $tmpDir = if ($st -and $st.CacheDir) { Join-Path $st.CacheDir 'pipelines' } else { [IO.Path]::GetTempPath() }
    try { New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null } catch { }
    $script:PbCancelFile = Join-Path $tmpDir ('preload-cancel-' + $PID + '-' + [guid]::NewGuid().ToString('N').Substring(0, 8) + '.flag')
    Remove-Item -LiteralPath $script:PbCancelFile -Force -ErrorAction SilentlyContinue

    $argStr = if ($wantAll) { "preload --all --cancel-file `"$($script:PbCancelFile)`"" } else { "preload --used --cancel-file `"$($script:PbCancelFile)`"" }
    # XIAOHU_STABLE_PATH=1: the prebuild runs through the same fixed path the game is then started through
    # (play-foxhound.ps1), so both use one GPU driver shader cache folder instead of one each.
    $pbDir = $repo
    $pbStable = if (Get-Command Test-StablePathEnabled -ErrorAction SilentlyContinue) { Test-StablePathEnabled -Repo $repo } else { "$($env:XIAOHU_STABLE_PATH)".Trim() -match '^(?i)(1|on|true|yes)$' }
    if ($pbStable -and (Get-Command Get-StableExe -ErrorAction SilentlyContinue)) {
        $viaLink = Get-StableExe $exe $repo
        if ($viaLink -and ($viaLink -ine $exe)) { $exe = $viaLink; $pbDir = Get-StableRepo $repo }
    }
    $psi = New-Object Diagnostics.ProcessStartInfo($exe, $argStr)
    $psi.WorkingDirectory = $pbDir
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = New-Object Text.UTF8Encoding($false)
    $psi.StandardErrorEncoding = $psi.StandardOutputEncoding
    $settingsPath = Get-SettingsPath
    if ($settingsPath) { $psi.EnvironmentVariables['VICTORY_MENU_FILE'] = $settingsPath }
    if ($st -and $st.CacheDir) {
        $psi.EnvironmentVariables['XIAOHU_CACHE_DIR'] = [string]$st.CacheDir
        $psi.EnvironmentVariables['VICTORY_CACHE_DIR'] = [string]$st.CacheDir
    }
    Set-OverlayShaderEnv $psi $settingsPath

    try {
        $proc = New-Object Diagnostics.Process
        $proc.StartInfo = $psi
        # The build's output is read with ReadLineAsync tasks that the window's own timer collects
        # (Read-PrebuildOutput). A script block as an OutputDataReceived handler is called on a
        # thread-pool thread, where PowerShell has no runspace: that ended the whole launcher
        # ("There is no Runspace available to run scripts in this thread").
        [void]$proc.Start()
        $script:PbProc = $proc
        $script:PbReads = Start-ProcessLineReads $proc
    } catch {
        Hide-PrebuildOverlay
        Show-PrepareFailure "Could not start shader build: $($_.Exception.Message)"
        return
    }

    $script:PbLogger = $null
    try {
        if (Get-Command New-ShaderBuildLogger -ErrorAction SilentlyContinue) {
            $pbLogsDir = if (Get-Command Get-XiaohuLogsDir -ErrorAction SilentlyContinue) { Get-XiaohuLogsDir } else { Join-Path $env:LOCALAPPDATA 'victory\logs' }
            $pbVer = if (Get-Command Get-XiaohuBadgeText -ErrorAction SilentlyContinue) { Get-XiaohuBadgeText $repo } else { $script:XiaohuBrand }
            $pbResumed = [bool]($st -and (-not $st.DriverChanged) -and [int]$st.WarmCount -gt 0)
            $pbResumedFrom = if ($pbResumed) { [int]$st.WarmCount } else { 0 }
            $pbResumedTotal = if ($st -and [int]$st.ListedTotal -gt 0) { [int]$st.ListedTotal } else { 0 }
            $script:PbLogger = New-ShaderBuildLogger -LogsDir $pbLogsDir -Scope $(if ($wantAll) { 'all' } else { 'common' }) -Threads ([Environment]::ProcessorCount) -Version $pbVer -Resumed $pbResumed -ResumedFrom $pbResumedFrom -ResumedTotal $pbResumedTotal -StartedAt $script:PbStartedAt
        }
    } catch { $script:PbLogger = $null }

    $ui.PbProgTitle.Text = if ($wantAll) { 'Building all shaders...' } else { 'Building common shaders...' }
    $ui.PbProgSub.Text = 'Running at below-normal priority (leaving CPU cores free). The game starts by itself when done.'
    $ui.PbProgBar.Value = 0
    $script:PbTranslateSeen = $false
    $ui.PbProgCount.Text = 'Starting...'
    $ui.PbProgRate.Text = '--'
    $ui.PbProgEta.Text = 'Estimating...'
    $ui.PbProgDetail.Text = 'Loading recorded pipeline list...'
    $ui.PbProgWarnBox.Visibility = 'Collapsed'
    $ui.PbProgWarnText.Text = ''
    $ui.PbProgPlayBtn.Content = 'Play now (common ready)'
    $ui.PbProgPlayBtn.IsEnabled = $false
    $ui.PbProgPlayBtn.Visibility = 'Collapsed'
    $ui.PbProgCancelBtn.Content = 'Cancel (keep progress)'
    $ui.PbProgCancelBtn.IsEnabled = $true
    $ui.PrebuildChoicePanel.Visibility = 'Collapsed'
    $ui.PrebuildProgressPanel.Visibility = 'Visible'
    $ui.PrebuildOverlay.Visibility = 'Visible'
    Set-LaunchButtonsEnabled $false
    Set-GameState 'warn' 'Building shaders...'
    Set-Status 'Building shaders before starting the game...'
    $PbTimer.Start()
}

# Collects the lines the shader build has written so far into $script:PbLines, on the window's own
# thread: each finished ReadLineAsync task gives one line and the next read is started. -ToEnd waits
# (shortly) for the rest once the build has ended.
$script:PbReads = $null
function Read-PrebuildOutput([switch]$ToEnd) {
    if (-not $script:PbProc -or -not $script:PbReads) { return }
    [void](Read-ProcessLines $script:PbProc $script:PbReads $script:PbLines -ToEnd:$ToEnd)
}

$PbTimer.Add_Tick({
        try {
            $ended = [bool]($script:PbProc -and $script:PbProc.HasExited)
            if ($ended) { Read-PrebuildOutput -ToEnd } else { Read-PrebuildOutput }
            $line = ''
            while ($script:PbLines.TryDequeue([ref]$line)) {
                $parsed = ConvertFrom-PreloadProgressLine $line
                if ($script:PbLogger) {
                    Write-ShaderBuildLogLine -Logger $script:PbLogger -RawLine $line -Parsed $parsed
                }
                if (-not $parsed) {
                    # Kept for Get-PrepareFailureText: why it ended lies in its last words.
                    $script:PbTail.Enqueue($line)
                    if ($script:PbTail.Count -gt 400) { [void]$script:PbTail.Dequeue() }
                    if ($line -match '^Preloading\s+(\d+)\s+') {
                        $script:PbLastTotal = [int]$Matches[1]
                        $ui.PbProgCount.Text = '0.0%'
                    }
                    continue
                }
                switch ($parsed.Kind) {
                    'resuming' {
                        $ui.PbProgDetail.Text = "Resuming: $($parsed.Cached.ToString('N0')) / $($parsed.Total.ToString('N0')) already built on disk."
                    }
                    'milestone' {
                        if ($parsed.Name -eq 'tier1_ready') {
                            $script:PbTier1Ready = $true
                            $ui.PbProgPlayBtn.Visibility = 'Visible'
                            $ui.PbProgPlayBtn.IsEnabled = $true
                            $ui.PbProgSub.Text = 'Menu and common shaders are ready. Click Play now to start immediately, or wait for the remaining world shaders.'
                            $earlyRaw = if ($env:XIAOHU_LAUNCHER_EARLY_START) { $env:XIAOHU_LAUNCHER_EARLY_START } elseif ($env:VICTORY_LAUNCHER_EARLY_START) { $env:VICTORY_LAUNCHER_EARLY_START } else { '' }
                            if ((Test-LauncherEarlyStart $earlyRaw) -and -not $script:PbCancelSent) {
                                $script:PbLaunchOnCancel = $true
                                $script:PbCancelSent = $true
                                $ui.PbProgPlayBtn.IsEnabled = $false
                                $ui.PbProgPlayBtn.Content = 'Starting game...'
                                $ui.PbProgCancelBtn.IsEnabled = $false
                                $ui.PbProgDetail.Text = 'Menu and common shaders ready; finishing flush and starting the game...'
                                if ($script:PbCancelFile) {
                                    try { [IO.File]::WriteAllText($script:PbCancelFile, "cancel`r`n") } catch { }
                                }
                            }
                        }
                    }
                    'translate' {
                        # One bar for both steps; the percent shown is the bar's own value (Get-PrebuildBarState).
                        $script:PbTranslateSeen = $true
                        $bar = Get-PrebuildBarState $parsed $true ([double]$ui.PbProgBar.Value) ([bool]$script:PbTier1Ready)
                        $ui.PbProgBar.Value = $bar.Value
                        $ui.PbProgCount.Text = $bar.Count
                        $ui.PbProgRate.Text = ("{0:N1} /s" -f $parsed.Rate)
                        $ui.PbProgEta.Text = 'Translating...'
                        $ui.PbProgDetail.Text = $bar.Detail
                    }
                    'compile' {
                        $script:PbLastDone = $parsed.Done
                        $script:PbLastTotal = $parsed.Total
                        $script:PbLastRate = $parsed.Rate
                        $script:PbLastEtaSec = $parsed.EtaSec
                        $bar = Get-PrebuildBarState $parsed ([bool]$script:PbTranslateSeen) ([double]$ui.PbProgBar.Value) ([bool]$script:PbTier1Ready)
                        $ui.PbProgBar.Value = $bar.Value
                        $ui.PbProgCount.Text = $bar.Count
                        $ui.PbProgRate.Text = ("{0:N1} /s" -f $parsed.Rate)
                        if ($parsed.EtaSec -ge 0) {
                            $ui.PbProgEta.Text = (Format-ApproxDuration ([double]$parsed.EtaSec) -Left)
                        } else {
                            $ui.PbProgEta.Text = 'Measuring...'
                        }
                        $ui.PbProgDetail.Text = $bar.Detail
                    }
                    'warning' {
                        $ui.PbProgWarnText.Text = [string]$parsed.Message
                        $ui.PbProgWarnBox.Visibility = 'Visible'
                    }
                    'error' {
                        $script:PbLastError = [string]$parsed.Message
                        $ui.PbProgWarnText.Text = [string]$parsed.Message
                        $ui.PbProgWarnBox.Visibility = 'Visible'
                    }
                }
            }

            if ($script:PbProc -and -not $script:PbProc.HasExited) { return }

            $PbTimer.Stop()
            $rc = if ($script:PbProc) { $script:PbProc.ExitCode } else { -1 }
            if ($script:PbLogger) {
                if ($rc -notin 0, 130 -and -not $script:PbLastError) {
                    $said = Get-LastErrorText $script:PbTail.ToArray()
                    if ($said) { Write-ShaderBuildLogLine -Logger $script:PbLogger -RawLine "ERROR: $said" }
                }
                Complete-ShaderBuildLog -Logger $script:PbLogger -ExitCode $rc -CancelRequested ([bool]$script:PbCancelSent)
                $script:PbLogger = $null
            }
            try { if ($script:PbProc) { $script:PbProc.Dispose() } } catch { }
            $script:PbProc = $null
            if ($script:PbCancelFile) { Remove-Item -LiteralPath $script:PbCancelFile -Force -ErrorAction SilentlyContinue; $script:PbCancelFile = '' }

            if ($script:PbCancelSent -or $rc -eq 130) {
                $wasStandalone = [bool]$script:PbStandalone
                $script:PbStandalone = $false
                Hide-PrebuildOverlay
                if (-not $wasStandalone -and $script:PbLaunchOnCancel) {
                    $script:PbLaunchOnCancel = $false
                    Set-Status 'Menu and common shaders ready. Starting the game...'
                    Start-GameNow -PrebuildHandled -PrebuildMode 'common'
                    return
                }
                Set-LaunchButtonsEnabled $true
                Set-GameState 'none' 'Game not running'
                Start-ShaderStatusRefresh
                Set-Status 'Shader build canceled. Shaders already built were kept; the next start will continue.'
                return
            }
            if ($rc -eq 0) {
                $wasStandalone = [bool]$script:PbStandalone
                $script:PbStandalone = $false
                $ui.PbProgBar.Value = 100
                Hide-PrebuildOverlay
                if ($wasStandalone) {
                    Set-LaunchButtonsEnabled $true
                    Set-GameState 'none' 'Game not running'
                    Start-ShaderStatusRefresh
                    Set-Status 'Shaders prepared and saved. Click PLAY whenever you are ready.'
                    return
                }
                # No status refresh here: it starts a short helper run of the program, and the game goes first.
                Set-Status 'Shaders ready. Starting the game...'
                Start-GameNow -PrebuildHandled -PrebuildMode $script:PbPendingChoice
                return
            }
            # Non-zero error (e.g. disk space too low): keep progress visible briefly or return cleanly with status error.
            $script:PbStandalone = $false
            Hide-PrebuildOverlay
            Set-LaunchButtonsEnabled $true
            Set-GameState 'none' 'Game not running'
            Start-ShaderStatusRefresh
            Show-PrepareFailure (Get-PrepareFailureText $rc $script:PbTail.ToArray() $script:PbLastError $script:PbExeDir)
        } catch {
            Set-Status "Watching shader build: $($_.Exception.Message)"
        }
    })

function Start-Game {
    if ($script:PreloadCmd -and -not $script:PreloadCmd.HasExited) { Set-Status 'Wait for shader preload to finish before starting the game.'; return }
    if ($script:PbProc -and -not $script:PbProc.HasExited) { Set-Status 'Shader build is already running.'; return }
    $c = Get-PlayCommand $script:Mode -RenderScale $script:RenderScale -FlipCover $script:FlipCover
    if (-not (Test-Path -LiteralPath $c.Path)) { Set-Status "$($c.File) is not in this folder. Extract the WHOLE zip, then start Xiaohu-Launcher.cmd from the extracted folder."; return }
    if ($script:Readings -and $script:Readings.GameDir -and (Get-Command Get-GameExeHealth -ErrorAction SilentlyContinue)) {
        $ge = Get-GameExeHealth ([string]$script:Readings.GameDir)
        if ($ge.State -eq 'incomplete') {
            $sz = Format-ShortBytes ([int64]$ge.Bytes)
            $msg = "game_scarlett_master.exe in $($script:Readings.GameDir) is only $sz (expected ~117 MB): an incomplete copy of the game (a copy or extraction was cut short). Copy the game folder again before playing."
            Set-Status "Incomplete game copy ($sz). Copy the game folder again."
            [void][System.Windows.MessageBox]::Show($window, $msg, 'Incomplete copy of the game', 'OK', 'Warning')
            return
        } elseif ($ge.State -eq 'cloud') {
            $msg = "game_scarlett_master.exe in $($script:Readings.GameDir) is a cloud file (OneDrive or similar) that is not downloaded on this PC. Right-click the game folder > Always keep on this device, or copy it to a local folder outside cloud storage."
            Set-Status 'Game files are cloud placeholders, not on this PC.'
            [void][System.Windows.MessageBox]::Show($window, $msg, 'Game files in cloud storage', 'OK', 'Warning')
            return
        }
    }
    if (-not (Confirm-ClearLeftoverGameProcesses)) { return }
    Save-Mode
    Save-RenderScale
    Save-FlipCover

    if (Get-Command Resolve-PrebuildDecision -ErrorAction SilentlyContinue) {
        $st = $script:ShaderStatus
        if ((-not $st -or -not (Test-ShaderStatusFitsMode $st)) -and (Get-Command Get-ShaderCacheStatus -ErrorAction SilentlyContinue)) {
            $st = Get-ShaderCacheStatus -Repo $repo -SettingsFile (Get-SettingsPath) -Ram16:($script:Mode -eq '16') -GpuName (Get-ReadGpuName)
            if ($st) { Show-ShaderStatus $st }
        }
        $saved = Get-SavedPrebuildChoice $script:SettingsDir
        $dec = Resolve-PrebuildDecision $st $saved
        switch ($dec.Action) {
            # What is built already, 'all' or 'common': 'all' for both made every pipeline at the start on a PC with no list yet.
            'launch'       { Start-GameNow -PrebuildHandled -PrebuildMode $dec.Choice; return }
            'launch_now'   { Start-GameNow -PrebuildHandled -PrebuildMode 'now'; return }
            'build_all'    { Start-PrebuildOverlay 'all'; return }
            'build_common' { Start-PrebuildOverlay 'common'; return }
            'prompt'       { Show-PrebuildChoiceDialog $dec $st; return }
        }
    }
    Start-GameNow
}

# The .cmd's window, then the game (victory.exe); when "Close the launcher while playing" is ON, once victory.exe
# has its window up the launcher exits so the game runs independently; when OFF (or if startup fails before the
# window opens), an F1 restart closes the window and starts the game again a few seconds later without one, so the
# launcher waits a little before it calls the game ended and restores itself.
$GameTimer.Add_Tick({
        try {
            $cmdAlive = [bool]($script:GameCmd -and -not $script:GameCmd.HasExited)
            $game = @(Get-GameProcesses)
            $gameRunning = $game.Count -gt 0
            $windowReady = if ($gameRunning -and $script:CloseOnLaunch) { Test-GameWindowReady $game } else { $false }
            if (-not $gameRunning -and -not $cmdAlive -and -not $script:IdleSince) { $script:IdleSince = Get-Date }
            $idleSec = if ($script:IdleSince) { ((Get-Date) - $script:IdleSince).TotalSeconds } else { 0.0 }
            $step = Resolve-GameWatchStep -CloseWhilePlaying ([bool]$script:CloseOnLaunch) -GameRunning $gameRunning -GameWindowReady $windowReady -CmdAlive $cmdAlive -GameSeen ([bool]$script:GameSeen) -IdleSeconds $idleSec
            $script:GameSeen = [bool]$step.GameSeen
            if ($step.ResetIdle) { $script:IdleSince = $null }
            if ($step.Action -eq 'close') {
                $GameTimer.Stop()
                $PreloadTimer.Stop()
                $script:Minimized = $false
                foreach ($j in @($script:Jobs)) { try { $j.Ps.Stop(); $j.Ps.Dispose(); $j.Rs.Dispose() } catch { } }
                $script:Jobs.Clear()
                $window.Close()
                return
            }
            if ($step.Action -in @('running', 'starting', 'waiting_cmd', 'grace')) {
                Set-GameState $step.StatusKind $step.StatusText
                return
            }
            $GameTimer.Stop()
            Set-LaunchButtonsEnabled $true
            Set-GameState 'none' 'Game not running'
            Update-LastRunBanner
            Start-ShaderStatusRefresh
            Update-ModsUi
            $endedMsg = if ($script:GameSeen) {
                $lr = Read-LastRunSummary -LocalAppData $env:LOCALAPPDATA -CheckEnvLog
                if ($lr -and $lr.Kind -eq 'crash') { "$($lr.Title) Use Report of the last run for details." }
                else { 'The game has ended. The Report page makes a report of that run.' }
            } else {
                'The console window was closed.'
            }
            Set-Status $endedMsg
            if ($script:Minimized) { $script:Minimized = $false; $window.WindowState = 'Normal'; [void]$window.Activate() }
        } catch { Set-Status "Watching the game: $($_.Exception.Message)" }
    })

# ---- Wiring -----------------------------------------------------------------------------------------------------

$script:JobTimer = New-Object Windows.Threading.DispatcherTimer
$script:JobTimer.Interval = [TimeSpan]::FromMilliseconds(120)
$script:JobTimer.Add_Tick({ Invoke-JobPump; if ($script:Jobs.Count -eq 0) { $script:JobTimer.Stop() } })

$ui.MinBtn.Add_Click({ $window.WindowState = 'Minimized' })
$ui.MaxBtn.Add_Click({ $window.WindowState = if ($window.WindowState -eq 'Maximized') { 'Normal' } else { 'Maximized' } })
$ui.CloseBtn.Add_Click({ $window.Close() })
$window.Add_StateChanged({
        # A maximized window reaches past the screen by its border: kept inside.
        $max = $window.WindowState -eq 'Maximized'
        $ui.RootBorder.Margin = if ($max) { New-Object Windows.Thickness(7) } else { New-Object Windows.Thickness(0) }
        $ui.MaxBtn.Content = if ($max) { [string][char]0xE923 } else { [string][char]0xE922 }
    })
$window.Add_Activated({
        if ($ui.PageSettings.Visibility -eq 'Visible' -or $ui.PageController.Visibility -eq 'Visible') { Update-SettingsUi -IfChanged }
        elseif ($ui.PageMods.Visibility -eq 'Visible') { Update-ModsUi }
    })
$ui.Pages.Add_SizeChanged({ Update-Layout })

$ui.NavPlay.Add_Checked({ Show-Page 'Play' })
$ui.NavSystem.Add_Checked({ Show-Page 'System' })
$ui.NavSaves.Add_Checked({ Show-Page 'Saves' })
$ui.NavMods.Add_Checked({ Show-Page 'Mods' })
$ui.NavController.Add_Checked({ Show-Page 'Controller' })
$ui.NavSettings.Add_Checked({ Show-Page 'Settings' })
$ui.NavReport.Add_Checked({ Show-Page 'Report' })
$ui.NavHelp.Add_Checked({ Show-Page 'Help' })
$ui.UpdateCheckBtn.Add_Click({ Start-UpdateCheck -Manual })
$ui.UpdateNowBtn.Add_Click({ Start-UpdateInstall })
$ui.UpdateLaterBtn.Add_Click({ Hide-UpdateBanner; Set-Status 'Update reminder hidden for this session.' })
$ui.UpdateNotesBtn.Add_Click({
        $url = if ($script:UpdateState -and $script:UpdateState.NotesUrl) { [string]$script:UpdateState.NotesUrl } else { $UpdateReleasesPageUrl }
        try {
            Start-Process -FilePath $url | Out-Null
            Set-Status "Opened release notes ($url) in your default browser."
        } catch {
            Set-Status "Could not open release notes ($url): $($_.Exception.Message)"
        }
    })
$ui.GlanceGpuBtn.Add_Click({ $ui.NavSystem.IsChecked = $true; Show-Page 'System' })
$ui.GlanceShaderBtn.Add_Click({ $ui.NavSystem.IsChecked = $true; Show-Page 'System' })
$ui.GlanceRamBtn.Add_Click({ $ui.NavSystem.IsChecked = $true; Show-Page 'System' })
$ui.GlanceFpsBtn.Add_Click({ $ui.NavReport.IsChecked = $true; Show-Page 'Report' })
$ui.PlayPcBadgeBtn.Add_Click({ $ui.NavSystem.IsChecked = $true; Show-Page 'System' })
$ui.PlayRecPillBtn.Add_Click({ if ($script:Recommended) { $script:ModeChangedInSession = $true; Select-Mode $script:Recommended -FromUser; Save-Mode; $ui.RecUse.IsEnabled = $false; Start-ShaderStatusRefresh } })
$ui.PlayPrepareBtn.Add_Click({ Show-PrepareShadersDialog })
$ui.PlayReportQuickBtn.Add_Click({ $ui.NavReport.IsChecked = $true; Show-Page 'Report'; Start-Report })
$ui.SysRefreshBtn.Add_Click({ Start-Readings })
$ui.LinkLogs.Add_Click({ Open-Logs }); $ui.TileLogs.Add_Click({ Open-Logs })
# Opens the shader / pipeline cache folder (XIAOHU_PIPELINE_CACHE_DIR, else the cache root the game uses).
$ui.LinkCache.Add_Click({
        $dir = if ($env:XIAOHU_PIPELINE_CACHE_DIR -and "$($env:XIAOHU_PIPELINE_CACHE_DIR)".Trim()) { "$($env:XIAOHU_PIPELINE_CACHE_DIR)".Trim() }
        elseif ($script:ShaderStatus -and $script:ShaderStatus.CacheDir) { [string]$script:ShaderStatus.CacheDir }
        elseif ($env:XIAOHU_CACHE_DIR -and "$($env:XIAOHU_CACHE_DIR)".Trim()) { "$($env:XIAOHU_CACHE_DIR)".Trim() }
        else { Join-Path $env:LOCALAPPDATA 'victory\cache' }
        if (-not (Test-Path -LiteralPath $dir)) { try { New-Item -ItemType Directory -Force -Path $dir | Out-Null } catch { } }
        Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$dir`"" | Out-Null
    })
$ui.LinkGuide.Add_Click({ Open-Guide }); $ui.TileGuide.Add_Click({ Open-Guide })
$ui.LinkKbm.Add_Click({ Open-Kbm }); $ui.TileKbm.Add_Click({ Open-Kbm })
$ui.TileFolder.Add_Click({ Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$repo`"" | Out-Null })
if (-not (Test-Path -LiteralPath (Join-Path $repo 'HOW-TO-RUN.md'))) {
    $ui.TileGuideSub.Text = if (Test-Path -LiteralPath (Join-Path $repo 'docs\setup-and-quickstart.md')) { 'docs\setup-and-quickstart.md' } else { 'README.md' }
}
if (Test-Path -LiteralPath (Join-Path $repo 'kbm.md')) { $ui.TileKbmSub.Text = 'kbm.md' }

$script:ModeChangedInSession = $false
$script:RenderScaleChangedInSession = $false
$script:FlipCoverChangedInSession = $false
$script:PipelineLruCapChangedInSession = $false

foreach ($m in $Modes) {
    $ui["Mode$($m.Id)"].Add_Click({
            param($s, $e)
            if ($script:Selecting) { return }
            $script:ModeChangedInSession = $true
            Select-Mode ([string]$s.Tag) -FromUser
            Save-Mode
            $ui.RecUse.IsEnabled = $script:Recommended -and $script:Mode -ne $script:Recommended
            Start-ShaderStatusRefresh
        })
}
foreach ($rsBtn in @($ui.ScaleMedium, $ui.ScaleHigh)) {
    $rsBtn.Add_Checked({
            param($s, $e)
            if ($script:Selecting) { return }
            $script:RenderScaleChangedInSession = $true
            Select-RenderScale ([string]$s.Tag)
            Save-RenderScale
        })
}
$ui.FlipCoverChk.Add_Click({
        if ($script:Selecting) { return }
        $script:FlipCoverChangedInSession = $true
        $choice = if ($ui.FlipCoverChk.IsChecked) { 'on' } else { 'off' }
        Select-FlipCover $choice
        Save-FlipCover
    })
$ui.PipeLruCapChk.Add_Click({
        if ($script:Selecting) { return }
        if (-not $ui.PipeLruCapChk.IsEnabled) { return }
        $script:PipelineLruCapChangedInSession = $true
        $choice = if ($ui.PipeLruCapChk.IsChecked) { 'on' } else { 'off' }
        Select-PipelineLruCap $choice
        Save-PipelineLruCap
    })
$ui.RecUse.Add_Click({ if ($script:Recommended) { $script:ModeChangedInSession = $true; Select-Mode $script:Recommended -FromUser; Save-Mode; $ui.RecUse.IsEnabled = $false; Start-ShaderStatusRefresh } })
$script:WithNeural = $false
$ui.PlayBtn.Add_Click({ $script:WithNeural = $false; Start-Game })
$ui.NeuralBtn.Add_Click({
        $gpu = "$(Get-ReadGpuName)"
        if ($gpu -and (Get-Command Test-NvidiaCard -ErrorAction SilentlyContinue) -and -not (Test-NvidiaCard $gpu)) {
            Set-Status 'The neural network is for NVIDIA cards for now: we have not tried it on others. Click PLAY for the usual start.'
            return
        }
        $script:WithNeural = $true
        Start-Game
    })
$ui.DriverPlayAnywayBtn.Add_Click({ $script:WithNeural = $false; Start-Game })
$ui.DriverDownloadBtn.Add_Click({
        if ($script:ReadOnlyMode) { return }
        $url = if ($script:DriverAdvice -and $script:DriverAdvice.DownloadUrl) { [string]$script:DriverAdvice.DownloadUrl } else { 'https://www.nvidia.com/Download/index.aspx' }
        try {
            Start-Process -FilePath $url | Out-Null
            Set-Status "Opened $url in your default browser."
        } catch {
            Set-Status "Could not open the driver download page ($url): $($_.Exception.Message)"
        }
    })
$ui.DriverSuppressChk.Add_Click({
        if ($script:DriverNoticeSyncing -or $script:ReadOnlyMode) { return }
        $ver = if ($script:DriverAdvice) { [string]$script:DriverAdvice.DriverVersion } else { '' }
        if (-not $ver) { return }
        $dismiss = [bool]$ui.DriverSuppressChk.IsChecked
        try {
            $null = Set-DriverNoticeDismissed $script:SettingsDir $ver $dismiss
            if ($dismiss) { Set-Status "Will not remind again for NVIDIA driver $ver (saved in launcher.ini)." }
            else { Set-Status "Reminder enabled again for NVIDIA driver $ver." }
        } catch {
            Set-Status (Get-SaveFailureText $_ 'Could not save launcher.ini: ')
        }
    })
$ui.PreloadBtn.Add_Click({ Show-PrepareShadersDialog })
$ui.SetPreloadBtn.Add_Click({ Show-PrepareShadersDialog })
$ui.PrepSkipBtn.Add_Click({ Hide-PrebuildOverlay; Set-Status 'Skipped optional shader preparation. Click PLAY anytime.' })
$ui.PrepStartBtn.Add_Click({ Start-PrepareShadersOverlay })
$ui.PrebuildPrefCombo.Add_SelectionChanged({
        if ($script:PrebuildPrefSyncing -or $script:ReadOnlyMode) { return }
        $sel = $ui.PrebuildPrefCombo.SelectedItem
        if (-not $sel) { return }
        $tag = [string]$sel.Tag
        if ($tag -in @('ask', 'all', 'common', 'now')) {
            try {
                Save-PrebuildChoice $script:SettingsDir $tag
                $ui.SetStatus.Text = "Saved shader build preference ($($sel.Content)) to launcher.ini."
            } catch {
                $ui.SetStatus.Text = Get-SaveFailureText $_ 'Could not save launcher.ini: '
            }
        }
    })
$ui.CloseOnPlayChk.Add_Click({
        if ($script:CloseWhilePlayingSyncing -or $script:ReadOnlyMode) { return }
        $on = [bool]$ui.CloseOnPlayChk.IsChecked
        $script:CloseWhilePlaying = $on
        $ui.CloseOnPlayChk.Content = if ($on) { 'On' } else { 'Off' }
        try {
            $null = Set-SavedCloseWhilePlaying $script:SettingsDir $on
            $ui.SetStatus.Text = if ($on) { 'Saved to launcher.ini: the launcher will close once the game window opens.' } else { 'Saved to launcher.ini: the launcher will stay open while playing.' }
        } catch {
            $ui.SetStatus.Text = Get-SaveFailureText $_ 'Could not save launcher.ini: '
        }
    })
$ui.LastRunReportBtn.Add_Click({
        $ui.NavReport.IsChecked = $true
        Show-Page 'Report'
        Start-Report
    })
$ui.PbCancelBtn.Add_Click({ Hide-PrebuildOverlay; Set-Status 'Ready.' })
$ui.PbContinueBtn.Add_Click({
        $picked = if ($ui.PbOptAll.IsChecked) { 'all' } elseif ($ui.PbOptNow.IsChecked) { 'now' } else { 'common' }
        if ($ui.PbRememberChk.IsChecked -and -not $script:ReadOnlyMode) {
            try { Save-PrebuildChoice $script:SettingsDir $picked; Sync-PrebuildPrefCombo } catch { }
        }
        if ($picked -eq 'now') {
            Hide-PrebuildOverlay
            Start-GameNow -PrebuildHandled -PrebuildMode 'now'
        } else {
            Start-PrebuildOverlay $picked
        }
    })
$ui.PbProgPlayBtn.Add_Click({
        if (-not $script:PbCancelSent -and $script:PbTier1Ready) {
            $script:PbLaunchOnCancel = $true
            $script:PbCancelSent = $true
            $ui.PbProgPlayBtn.IsEnabled = $false
            $ui.PbProgPlayBtn.Content = 'Starting game...'
            $ui.PbProgCancelBtn.IsEnabled = $false
            $ui.PbProgDetail.Text = 'Saving progress and starting the game with menu and common shaders ready...'
            if ($script:PbCancelFile) {
                try { [IO.File]::WriteAllText($script:PbCancelFile, "cancel`r`n") } catch { }
            }
        }
    })
$ui.PbProgCancelBtn.Add_Click({
        if (-not $script:PbCancelSent) {
            $script:PbCancelSent = $true
            $ui.PbProgPlayBtn.IsEnabled = $false
            $ui.PbProgCancelBtn.IsEnabled = $false
            $ui.PbProgCancelBtn.Content = 'Saving progress...'
            $ui.PbProgDetail.Text = 'Canceling and flushing shaders already built to disk...'
            if ($script:PbCancelFile) {
                try { [IO.File]::WriteAllText($script:PbCancelFile, "cancel`r`n") } catch { }
            }
        }
    })
$ui.CheckBtn.Add_Click({
        $pipeElig = [bool]($script:PipelineLruCapEligibility -and $script:PipelineLruCapEligibility.Eligible)
        $launch = Resolve-LauncherPlayLaunch -SettingsPath (Get-SettingsPath) -Mode $script:Mode -Check -RenderScale $script:RenderScale -FlipCover $script:FlipCover `
            -PipelineLruCap 'off' -PipelineLruCapEligible $pipeElig `
            -ModeChangedInSession ([bool]$script:ModeChangedInSession) `
            -RenderScaleChangedInSession ([bool]$script:RenderScaleChangedInSession) `
            -FlipCoverChangedInSession ([bool]$script:FlipCoverChangedInSession) `
            -PipelineLruCapChangedInSession ([bool]$script:PipelineLruCapChangedInSession) `
            -NoWrite
        $c = $launch.Command
        if (Test-Path -LiteralPath $c.Path) {
            $prevRenderScale = $env:GTA6_RENDER_SCALE
            $prevFlipCover = $env:XIAOHU_FLIP_COVER
            $prevPipeLruCap = $env:XIAOHU_PIPELINE_LRU_CAP
            try {
                if ($launch.Env.ContainsKey('GTA6_RENDER_SCALE')) { $env:GTA6_RENDER_SCALE = $launch.Env['GTA6_RENDER_SCALE'] } else { Remove-Item Env:GTA6_RENDER_SCALE -ErrorAction SilentlyContinue }
                if ($launch.Env.ContainsKey('XIAOHU_FLIP_COVER')) { $env:XIAOHU_FLIP_COVER = $launch.Env['XIAOHU_FLIP_COVER'] } else { Remove-Item Env:XIAOHU_FLIP_COVER -ErrorAction SilentlyContinue }
                if ($launch.Env.ContainsKey('XIAOHU_PIPELINE_LRU_CAP')) { $env:XIAOHU_PIPELINE_LRU_CAP = $launch.Env['XIAOHU_PIPELINE_LRU_CAP'] } else { Remove-Item Env:XIAOHU_PIPELINE_LRU_CAP -ErrorAction SilentlyContinue }
                Start-CmdWindow $c.Arguments $repo | Out-Null
                Set-Status "Started $($c.File) check in a console window."
            } finally {
                if ($null -ne $prevRenderScale) { $env:GTA6_RENDER_SCALE = $prevRenderScale } else { Remove-Item Env:GTA6_RENDER_SCALE -ErrorAction SilentlyContinue }
                if ($null -ne $prevFlipCover) { $env:XIAOHU_FLIP_COVER = $prevFlipCover } else { Remove-Item Env:XIAOHU_FLIP_COVER -ErrorAction SilentlyContinue }
                if ($null -ne $prevPipeLruCap) { $env:XIAOHU_PIPELINE_LRU_CAP = $prevPipeLruCap } else { Remove-Item Env:XIAOHU_PIPELINE_LRU_CAP -ErrorAction SilentlyContinue }
            }
        }
        else { Set-Status "$($c.File) is not in this folder." }
    })
$ui.GameBrowse.Add_Click({
        $dlg = New-Object Microsoft.Win32.OpenFileDialog
        $dlg.Title = 'Pick game_scarlett_master.exe in your game folder'
        $dlg.Filter = 'The game (game_scarlett_master.exe)|game_scarlett_master.exe|All files (*.*)|*.*'
        $start = if ($script:Readings -and $script:Readings.GameDir) { $script:Readings.GameDir } elseif ($script:Readings -and $script:Readings.TomlGame) { $script:Readings.TomlGame } else { '' }
        if ($start -and (Test-Path -LiteralPath $start)) { $dlg.InitialDirectory = $start }
        if ($dlg.ShowDialog($window) -eq $true) {
            $folder = [IO.Path]::GetDirectoryName($dlg.FileName)
            try { $saved = Save-GameDir $repo $folder }
            catch {
                $why = Get-SaveFailureText $_ 'Could not write game_dir.txt: '
                Set-Status $why
                [void][System.Windows.MessageBox]::Show($window, $why, $script:LauncherTitle, 'OK', 'Warning')
                return
            }
            if ($saved) { Set-Status "Saved in game_dir.txt: $saved"; Start-Readings }
            else { Set-Status "No game_scarlett_master.exe with its data (shaders.rpf or MicrosoftGame.config) in $folder." }
        }
    })
$ui.GameOpen.Add_Click({ if ($script:Readings -and $script:Readings.GameDir) { Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$($script:Readings.GameDir)`"" | Out-Null } })
$ui.DlssGet.Add_Click({ Start-SdkTool 'Get-NVIDIA-DLSS.cmd' 'NVIDIA DLSS' 'DlssGet' })
$ui.FsrGet.Add_Click({ Start-SdkTool 'Get-AMD-FSR.cmd' 'AMD FSR' 'FsrGet' })
$ui.VfgGet.Add_Click({ Start-SdkTool 'Get-NVIDIA-VFG.cmd' 'NVIDIA VFG' 'VfgGet' })
$ui.Dlss5Pick.Add_Click({
        if ($script:ReadOnlyMode) { return }
        $dlg = New-Object Microsoft.Win32.OpenFileDialog
        $dlg.Title = 'Pick your own nvngx_dlssnr.dll'
        $dlg.Filter = 'DLSS 5 (nvngx_dlssnr.dll)|nvngx_dlssnr.dll'
        if ($dlg.ShowDialog($window) -ne $true) { return }
        $ui.Dlss5Pick.IsEnabled = $false
        Set-Status 'Checking the file for NVIDIA''s signature...'
        Start-Background $RunDlss5Import @($scripts, $repo, $dlg.FileName) {
            param($res, $err)
            $ui.Dlss5Pick.IsEnabled = $true
            $text = if ($err) { "$err" } else { [string]$res.Text }
            if (-not $err -and $res.Ok) { Start-Readings }
            else { [void][System.Windows.MessageBox]::Show($window, $text, $script:LauncherTitle, 'OK', 'Information') }
            Set-Status $text
        }
    })
$ui.Dlss5Open.Add_Click({
        if ($script:ReadOnlyMode) { return }
        $dir = Join-Path $repo $dlss5Folder
        try { [void][IO.Directory]::CreateDirectory($dir); Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$dir`"" | Out-Null }
        catch { Set-Status "Could not open ${dir}: $($_.Exception.Message)" }
    })
$ui.D3d12Get.Add_Click({ Start-SdkTool 'Get-D3D12.cmd' 'D3D12 Agility SDK' 'D3d12Get' })
$ui.SavesOpenBtn.Add_Click({
        $p = Get-SavePaths
        $target = if ($p.SavesDir -and (Test-Path -LiteralPath $p.SavesDir -PathType Container)) { $p.SavesDir }
            elseif ($p.TitleDir -and (Test-Path -LiteralPath $p.TitleDir -PathType Container)) { $p.TitleDir }
            elseif ($p.DataDir -and (Test-Path -LiteralPath $p.DataDir -PathType Container)) { $p.DataDir }
            else { '' }
        if ($target) {
            Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$target`"" | Out-Null
            Set-Status "Opened $target"
        } else {
            Set-Status "Save folder does not exist yet: $($p.SavesDir)"
        }
    })
$ui.BackupsOpenBtn.Add_Click({
        $p = Get-SavePaths
        if ($p.BackupsDir -and (Test-Path -LiteralPath $p.BackupsDir -PathType Container)) {
            Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$($p.BackupsDir)`"" | Out-Null
            Set-Status "Opened $($p.BackupsDir)"
        } elseif ($p.TitleDir -and (Test-Path -LiteralPath $p.TitleDir -PathType Container)) {
            Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$($p.TitleDir)`"" | Out-Null
            Set-Status 'No save backups yet (created automatically on save import). Opened title data folder.'
        } else {
            Set-Status "Backups folder does not exist yet: $($p.BackupsDir)"
        }
    })
$ui.SavesImportFolderBtn.Add_Click({
        try {
            Add-Type -AssemblyName System.Windows.Forms
            $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
            $dlg.Description = 'Select a save folder (install root, data, 7952987A, saves, XUID, SCID, or containers folder)'
            $dlg.ShowNewFolderButton = $false
            if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK -and $dlg.SelectedPath) {
                Start-SaveImport $dlg.SelectedPath
            }
        } catch {
            $ui.SavesStatus.Text = "Could not open folder picker: $($_.Exception.Message)"
            $ui.SavesStatus.Foreground = $Brush.bad
        }
    })
$ui.SavesImportZipBtn.Add_Click({
        $dlg = New-Object Microsoft.Win32.OpenFileDialog
        $dlg.Title = 'Select a save .zip archive to import'
        $dlg.Filter = 'Save archives (*.zip)|*.zip|All files (*.*)|*.*'
        $p = Get-SavePaths
        if ($p.BackupsDir -and (Test-Path -LiteralPath $p.BackupsDir -PathType Container)) { $dlg.InitialDirectory = $p.BackupsDir }
        if ($dlg.ShowDialog($window) -eq $true -and $dlg.FileName) {
            Start-SaveImport $dlg.FileName
        }
    })
$ui.Card6ApplyBtn.Add_Click({
        if ($script:ReadOnlyMode) { return }
        Invoke-SettingsChange {
            param($en)
            $null = Apply-Card6ProfileToEntries $en
            'Opt-in 6 GB VRAM profile applied (Series S, RT off, frame gen off, Texture Detail -1, stream budget 2500 MB, Performance scale).'
        }
        if (-not $script:SettingsSaved) { Set-Status $ui.SetStatus.Text; return }
        $script:ModeChangedInSession = $true
        Select-Mode '7' -FromUser
        Save-Mode
        $script:RenderScaleChangedInSession = $true
        Select-RenderScale 'medium'
        Save-RenderScale
        Set-Status '6 GB VRAM profile applied to victory-settings.txt (Mode 7 + Medium 0.58 scale). Refreshing This PC...'
        Start-Readings
    })
$ui.NvHeapFixBtn.Add_Click({
        $cmd = Join-Path $repo 'Fix-NVIDIA-ShaderHeap.cmd'
        if (-not (Test-Path -LiteralPath $cmd -PathType Leaf)) {
            Set-Status 'Fix-NVIDIA-ShaderHeap.cmd is not in this folder.'
            return
        }
        $targetMB = if ("$($ui.NvHeapFixBtn.Tag)" -eq '1024') { 1024 } else { 2048 }
        $targetLabel = if ($targetMB -eq 1024) { '1 GB' } else { '2 GB' }
        $fixExe = Resolve-VictoryBinary
        if ($fixExe -and (Get-Command Test-StablePathEnabled -ErrorAction SilentlyContinue) -and (Test-StablePathEnabled -Repo $repo) -and (Get-Command Get-StableExe -ErrorAction SilentlyContinue)) {
            $fixExe = Get-StableExe $fixExe $repo
        }
        $ui.NvHeapFixBtn.IsEnabled = $false
        $ui.NvHeapFixBtn.Content = 'Applying...'
        Set-Status "Running Fix-NVIDIA-ShaderHeap.cmd (approve the UAC prompt to set $targetMB MiB)..."
        Start-Background $RunNvHeapFix @($cmd, $repo, $targetMB, $fixExe) {
            param($res, $err)
            $ui.NvHeapFixBtn.Content = "Fix Shader Heap ($targetLabel)"
            if ($res -and $res.Ok) {
                Set-Status "NVIDIA shader heap updated to $targetMB MiB. Refreshing This PC..."
            } elseif ($res -and $res.Code -eq 3) {
                Set-Status "NVIDIA shader heap NOT changed: executable belongs to another program's NVIDIA profile. See the NVIDIA Shader Heap row for both choices."
            } else {
                $lastLine = if ($res -and $res.Output) {
                    @("$($res.Output)" -split '\r?\n' | ForEach-Object { $_.Trim() } | Where-Object { $_ } | Select-Object -Last 1) -join ''
                } else { '' }
                $why = if ($err) { $err } elseif ($lastLine) { $lastLine } else { 'UAC canceled or failed' }
                Set-Status "NVIDIA shader heap fix did not complete: $why"
            }
            Start-Readings
        }
    })

$ui.SetOpenFolder.Add_Click({
        $p = Get-SettingsPath
        if (Test-Path -LiteralPath $p) { Start-Process -FilePath 'explorer.exe' -ArgumentList "/select,`"$p`"" | Out-Null }
        else { Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$($script:SettingsDir)`"" | Out-Null }
    })
$ui.SetReload.Add_Click({ if ($null -eq $script:F1Schema) { Start-F1SchemaLoad }; $script:SetStamp = ''; Update-SettingsUi; $ui.SetStatus.Text = 'Read again.'; Start-ShaderStatusRefresh })
$ui.SetList.Add_SelectionChanged({
        $row = $ui.SetList.SelectedItem
        $ui.SetRemove.IsEnabled = $null -ne $row
        if ($row) {
            $ui.SetName.Text = [string]$row.Row['Name']
            $e = ConvertTo-SettingEntry ([string]$row.Row['Raw'])
            $ui.SetValue.Text = $e.Value
        }
    })
$ui.SetAdd.Add_Click({
        $r = ConvertFrom-SettingLine ("$($ui.SetName.Text)=$($ui.SetValue.Text)")
        if (-not $r.Ok) { $ui.SetStatus.Text = "Not added: $($r.Why)."; return }
        Invoke-SettingsChange { param($en) $how = Set-SettingEntry $en $r.Name $r.Value; "$($r.Name) $how$(if ($r.Value -eq '') { ' (empty: back to the default)' })$(if ($r.Notes.Count) { " ($($r.Notes -join ', '))" })." }
    })
$ui.SetRemove.Add_Click({
        $row = $ui.SetList.SelectedItem
        if (-not $row) { return }
        $raw = [string]$row.Row['Raw']; $name = [string]$row.Row['Name']
        Invoke-SettingsChange {
            param($en)
            switch (Remove-SettingChoice $en $raw $name) {
                'removed' { "Removed $name." }
                'emptied' { "$name is back at its default. The empty line stays: it keeps out what was chosen earlier in the F1 menu." }
                default { "$name was no longer in the file." }
            }
        }
    })
$ui.SetClear.Add_Click({ $ui.SetName.Text = ''; $ui.SetValue.Text = ''; $ui.SetList.SelectedItem = $null })
$ui.PasteCheck.Add_Click({ Show-PasteResult (ConvertFrom-PastedLines $ui.PasteBox.Text) })
$ui.PasteAdd.Add_Click({
        $p = ConvertFrom-PastedLines $ui.PasteBox.Text
        if (-not $p.Good.Count) { Show-PasteResult $p; $ui.SetStatus.Text = 'Nothing to add.'; return }
        Invoke-SettingsChange { param($en) foreach ($g in $p.Good) { [void](Set-SettingEntry $en $g.Name $g.Value) }; "$($p.Good.Count) line(s) added or changed." }
        Show-PasteResult $p -Added
        if (-not $p.Bad.Count) { $ui.PasteBox.Text = '' }
    })
foreach ($pr in $Presets) {
    $ui[$pr.Id].Tag = $pr.Line
    $ui[$pr.Id].Add_Click({
            param($s, $e)
            if ($s.Name -eq 'PresetCard6') {
                Invoke-SettingsChange {
                    param($en)
                    $null = Apply-Card6ProfileToEntries $en
                    '6 GB VRAM profile applied (Series S, RT off, frame gen off, Texture Detail -1, stream budget 2500 MB).'
                }
                return
            }
            $r = ConvertFrom-SettingLine ([string]$s.Tag)
            Invoke-SettingsChange { param($en) [void](Set-SettingEntry $en $r.Name $r.Value); "$($r.Name)=$($r.Value) added." }
        })
}
$ui.SetReset.Add_Click({
        $p = Get-SettingsPath
        # The game writes both files itself while it runs, and at its end.
        $running = { if (@(Get-GameProcesses).Count) { $ui.SetStatus.Text = 'Not reset: the game is running. Close it first.'; $true } else { $false } }
        if (& $running) { return }
        $data = if (Get-Command Get-GameDataDir -ErrorAction SilentlyContinue) { Get-GameDataDir (Read-VictorySettingsMap $p) $repo } else { '' }
        $inis = @(Get-GameIniFiles $data)
        $what = "$p$(if ($inis.Count) { "`n$($inis -join "`n")" })"
        if (-not $script:ResetTexts) { Set-ResetTexts (Read-LocaleCatalog $repo (Get-DesiredLocaleTag (Read-SettingsFile $p))) }
        $answer = [System.Windows.MessageBox]::Show($window, "$($script:ResetTexts.ask)`n`n$what`n`n$($script:ResetTexts.about)", $script:ResetTexts.title, 'YesNo', 'Warning')
        if ($answer -ne 'Yes' -or (& $running)) { return }
        try {
            $b = Reset-SettingsFile $p $data (Get-OldSettingsFile)
            Update-SettingsUi
            $kept = @(@($b.Settings) + @($b.Ini) | Where-Object { $_ } | ForEach-Object { [IO.Path]::GetFileName($_) }) -join ' and '
            $ui.SetStatus.Text = "Reset.$(if ($kept) { " The old choices are kept as $kept." })"
            Start-ShaderStatusRefresh
        }
        catch { $ui.SetStatus.Text = Get-SaveFailureText $_ 'Not reset: ' }
    })
$ui.StrayMerge.Add_Click({
        try { $n = Merge-StraySettings $script:SettingsDir $script:Stray; Update-SettingsUi; $ui.SetStatus.Text = "Moved $n line(s) into $SettingsName."; Start-ShaderStatusRefresh }
        catch { $ui.SetStatus.Text = Get-SaveFailureText $_ 'Not moved: ' }
    })
$ui.F1RetryBtn.Add_Click({ Start-F1SchemaLoad })
$ui.F1SearchBox.Add_TextChanged({ Update-F1SearchFilter })
$ui.F1SearchClear.Add_Click({ $ui.F1SearchBox.Text = ''; [void]$ui.F1SearchBox.Focus() })

$ui.ModsLoadToggle.Add_Click({
        if ($script:ModsSyncing) { return }
        $wantOn = [bool]$ui.ModsLoadToggle.IsChecked
        try {
            Set-LoadModsEnabled (Get-SettingsPath) $wantOn
            $script:SetStamp = ''
            $msg = if ($wantOn) { 'Load mods switched on (XIAOHU_NO_MODS cleared in victory-settings.txt).' } else { 'Load mods switched off (XIAOHU_NO_MODS=1 saved in victory-settings.txt).' }
            Set-ModsActionMessage $msg $(if ($wantOn) { 'ok' } else { 'warn' })
            Set-Status $msg
        } catch {
            $why = Get-SaveFailureText $_ 'Could not save Load mods switch: '
            Set-ModsActionMessage $why 'bad'
            Set-Status $why
        }
        Update-ModsUi
    })
$ui.ModsOpenFolderBtn.Add_Click({
        $ctx = Get-ActiveModsContext
        $dir = $ctx.TargetModsDir
        try {
            if (-not $script:ReadOnlyMode) {
                New-Item -ItemType Directory -Force -Path $dir | Out-Null
            }
            if (Test-Path -LiteralPath $dir -PathType Container) {
                Start-Process -FilePath 'explorer.exe' -ArgumentList "`"$dir`"" | Out-Null
                Set-Status "Opened $dir"
            }
        } catch {
            Set-ModsActionMessage "Could not open mods folder: $($_.Exception.Message)" 'bad'
        }
    })
$ui.ModsAddBtn.Add_Click({
        $dlg = New-Object Microsoft.Win32.OpenFileDialog
        $dlg.Title = 'Add a mod (.dll, .asi, or .zip)'
        $dlg.Filter = 'Mod files (*.dll;*.asi;*.zip)|*.dll;*.asi;*.zip|DLL / ASI mods (*.dll;*.asi)|*.dll;*.asi|Zip archives (*.zip)|*.zip|All files (*.*)|*.*'
        $dlg.Multiselect = $true
        if ($dlg.ShowDialog($window) -eq $true -and $dlg.FileNames -and $dlg.FileNames.Count -gt 0) {
            $ctx = Get-ActiveModsContext
            $notes = New-Object System.Collections.ArrayList
            $errors = New-Object System.Collections.ArrayList
            foreach ($fn in $dlg.FileNames) {
                $r = Install-ModFromPath -SourcePath $fn -TargetModsDir $ctx.TargetModsDir
                if ($r.Ok) {
                    if ($r.Note) { [void]$notes.Add($r.Note) }
                } else {
                    [void]$errors.Add($r.Error)
                }
            }
            if ($errors.Count -gt 0) {
                $msg = ($errors -join ' ')
                if ($notes.Count -gt 0) { $msg = ($notes -join ' ') + ' ' + $msg }
                Set-ModsActionMessage $msg 'bad'
                Set-Status $msg
            } elseif ($notes.Count -gt 0) {
                $msg = ($notes -join ' ')
                Set-ModsActionMessage $msg 'ok'
                Set-Status $msg
            }
            Update-ModsUi
        }
    })
$ui.ModsRefreshBtn.Add_Click({
        Update-ModsUi
        Set-ModsActionMessage 'Mod list refreshed.' 'muted'
        Set-Status 'Mod list refreshed.'
    })

$ui.RepMake.Add_Click({ Start-Report })
$ui.RepCopy.Add_Click({
        for ($i = 0; $i -lt 5; $i++) {
            try { [Windows.Clipboard]::SetText($ui.RepText.Text); $ui.RepStatus.Text = 'Copied: paste it where you were asked for it.'; return } catch { Start-Sleep -Milliseconds 80 }
        }
        $ui.RepStatus.Text = 'The clipboard was busy: try Copy again.'
    })

# The controller (its parts are above Test-PadParts). The timer runs only while this window is in front.
$script:Pad = @{ Api = $null; Slot = -1; Starting = $false; Asked = $false; State = @{ Held = -1; Repeat = ''; At = [datetime]::MinValue } }
$PadTimer = New-Object Windows.Threading.DispatcherTimer
$PadTimer.Interval = [TimeSpan]::FromSeconds(3)
$PadNav = 'NavPlay', 'NavSystem', 'NavSaves', 'NavMods', 'NavController', 'NavSettings', 'NavReport', 'NavHelp'

function Invoke-PadAction([string]$Press) {
    $asked = $ui.PrebuildOverlay.Visibility -eq 'Visible'
    if (Invoke-PadPress $Press $(if ($asked) { $ui.PrebuildOverlay } else { $ui.RootBorder })) { return }
    if ($asked) {
        # As the Esc key: not while shaders are being built.
        if ($Press -eq 'Back' -and $ui.PrebuildProgressPanel.Visibility -ne 'Visible') { Hide-PrebuildOverlay; [void]$ui.PlayBtn.Focus() }
        return
    }
    $open = @($PadNav | Where-Object { $ui[$_].Visibility -eq 'Visible' -and $ui[$_].IsEnabled })
    if (-not $open.Count) { return }
    $at = [Math]::Max(0, [Array]::IndexOf($open, [string]@($open | Where-Object { $ui[$_].IsChecked })[0]))
    switch -Wildcard ($Press) {
        'Back' { [void]$ui[$open[$at]].Focus() }
        'Prev' { $at = ($at + $open.Count - 1) % $open.Count; $ui[$open[$at]].IsChecked = $true; [void]$ui[$open[$at]].Focus() }
        'Next' { $at = ($at + 1) % $open.Count; $ui[$open[$at]].IsChecked = $true; [void]$ui[$open[$at]].Focus() }
        'Scroll*' {
            $page = $ui[$open[$at] -replace '^Nav', 'Page']
            if ($page -eq $ui.PagePlay) { $page = $ui.PlayScroll }
            if ($page -is [Windows.Controls.ScrollViewer]) { $page.ScrollToVerticalOffset($page.VerticalOffset + $(if ($Press -eq 'ScrollUp') { -40 } else { 40 })) }
        }
    }
}

$PadTimer.Add_Tick({
        $p = $script:Pad
        if ($p.Slot -ge 0) {
            $held = $p.Api::Held($p.Slot)
            if ($held -ge 0) { foreach ($press in @(Read-PadPresses $p.State $held (Get-Date))) { Invoke-PadAction $press }; return }
            $p.Slot = -1; $PadTimer.Interval = [TimeSpan]::FromSeconds(3)
            return
        }
        $next = Step-PadSearch $p (Test-PadListed) {
            Start-Background {
                param([string]$Code)
                if (-not ('XiaohuPad' -as [type])) { Add-Type -TypeDefinition $Code }
                $type = 'XiaohuPad' -as [type]
                @{ Api = $type; Slot = $type::Find() }
            } @($PadCode) {
                param($found, $err)
                # Without the compiler (a PC with rules of its own) it stays at this one try.
                if ($err -or -not $found -or -not $found.Api) { return }
                $script:Pad.Api = $found.Api; $script:Pad.Slot = $found.Slot; $script:Pad.State.Held = -1; $script:Pad.Starting = $false
                if ($found.Slot -ge 0) { $PadTimer.Interval = [TimeSpan]::FromMilliseconds(40) }
            }
        }
        $PadTimer.Interval = [TimeSpan]::FromMilliseconds(1000 * $next)
    })
if ((Test-LauncherPad) -and -not $SelfTest -and -not $Snapshot) {
    $window.Add_Activated({ $script:Pad.State.Held = -1; $PadTimer.Start() })
    $window.Add_Deactivated({ $PadTimer.Stop() })
}

$window.Add_PreviewKeyDown({
        param($s, $e)
        $K = [Windows.Input.Key]
        if ($ui.PrebuildOverlay.Visibility -eq 'Visible') {
            if ($ui.PrebuildChoicePanel.Visibility -eq 'Visible') {
                if ($e.Key -eq $K::Escape) { Hide-PrebuildOverlay; $e.Handled = $true; return }
                if ($e.Key -eq $K::Enter) { $ui.PbContinueBtn.RaiseEvent((New-Object Windows.RoutedEventArgs([Windows.Controls.Primitives.ButtonBase]::ClickEvent))); $e.Handled = $true; return }
            }
            if ($ui.PrebuildPreparePanel -and $ui.PrebuildPreparePanel.Visibility -eq 'Visible') {
                if ($e.Key -eq $K::Escape) { Hide-PrebuildOverlay; $e.Handled = $true; return }
            }
            return
        }
        $ctrl = ([Windows.Input.Keyboard]::Modifiers -band [Windows.Input.ModifierKeys]::Control) -ne 0
        if ($e.Key -eq $K::F5) { Start-Readings; $e.Handled = $true; return }
        if (-not $ctrl) { return }
        if ($e.Key -eq $K::D1 -or $e.Key -eq $K::NumPad1) { $ui.NavPlay.IsChecked = $true; $e.Handled = $true }
        elseif ($e.Key -eq $K::D2 -or $e.Key -eq $K::NumPad2) { $ui.NavSystem.IsChecked = $true; $e.Handled = $true }
        elseif ($e.Key -eq $K::D3 -or $e.Key -eq $K::NumPad3) { $ui.NavSaves.IsChecked = $true; $e.Handled = $true }
        elseif ($e.Key -eq $K::D4 -or $e.Key -eq $K::NumPad4) { $ui.NavMods.IsChecked = $true; $e.Handled = $true }
        elseif ($e.Key -eq $K::D5 -or $e.Key -eq $K::NumPad5) { $ui.NavSettings.IsChecked = $true; $e.Handled = $true }
        elseif ($e.Key -eq $K::D6 -or $e.Key -eq $K::NumPad6) { $ui.NavReport.IsChecked = $true; $e.Handled = $true }
        elseif ($e.Key -eq $K::D7 -or $e.Key -eq $K::NumPad7) { $ui.NavHelp.IsChecked = $true; $e.Handled = $true }
        elseif ($e.Key -eq $K::D8 -or $e.Key -eq $K::NumPad8) { $ui.NavController.IsChecked = $true; $e.Handled = $true }
        elseif ($e.Key -eq $K::Enter) { if ($ui.PagePlay.Visibility -eq 'Visible' -and $ui.PlayBtn.IsEnabled) { $script:WithNeural = $false; Start-Game; $e.Handled = $true } }
    })

# ---- Start ------------------------------------------------------------------------------------------------------

function Initialize-Window {
    if (-not $script:ReadOnlyMode -and -not $Snapshot -and -not $SelfTest) {
        Remove-StaleUpdateStaging $repo
    }
    $script:ModeChangedInSession = $false
    $script:RenderScaleChangedInSession = $false
    $script:FlipCoverChangedInSession = $false
    $script:PipelineLruCapChangedInSession = $false
    $ini = Read-LauncherIni $script:SettingsDir
    $script:ModeSaved = Test-SavedModeChoice $ini
    Select-Mode $(if ($script:ModeSaved) { $ini['mode'] } else { '3' })
    Select-RenderScale ([string]$ini[$RenderScaleIniKey])
    Select-FlipCover ([string]$ini[$FlipCoverIniKey])
    Select-PipelineLruCap ([string]$ini[$PipeLruCapIniKey])
    Sync-PrebuildPrefCombo
    Sync-CloseWhilePlayingChk
    Update-LastRunBanner
    Update-SettingsUi
    Update-SavesUi
    Update-ModsUi
    Start-F1SchemaLoad
    Start-Readings
    if (-not $script:ReadOnlyMode -and -not $Snapshot -and -not $SelfTest -and $CloseAfter -le 0) {
        Start-UpdateCheck
    }
}

# Never larger than the screen's work area (large text scaling on a small screen).
try {
    $wa = [System.Windows.SystemParameters]::WorkArea
    $window.Width = [Math]::Max(720, [Math]::Min(1200, $wa.Width - 24))
    $window.Height = [Math]::Max(460, [Math]::Min(800, $wa.Height - 24))
} catch { }

# ---- Self-test --------------------------------------------------------------------------------------------------

function Invoke-SelfTest {
    $fails = New-Object System.Collections.Generic.List[string]
    $check = { param($cond, [string]$what) if ($cond) { Write-Host "ok: $what" } else { Write-Host "FAIL: $what"; $fails.Add($what) } }
    Write-Host "self-test under $(if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh' } else { 'Windows PowerShell' }) $($PSVersionTable.PSVersion)"
    $realStampsBefore = Get-RealSettingsWatchStamps $repo
    & $check ($null -ne $window) 'window built from the XAML'
    $need = @('NeuralBtn', 'RootBorder', 'HeaderAppIcon', 'HeaderBrandText', 'VersionText', 'NavPlay', 'NavSystem', 'NavSaves', 'NavMods', 'NavController', 'NavSettings', 'NavReport', 'NavHelp', 'PlayBtn', 'PlayPrepareBtn', 'PlayReportQuickBtn', 'CheckBtn', 'SysRefreshBtn', 'RecTitle', 'RecUse', 'CheckList', 'ModeGrid',
        'PrebuildPreparePanel', 'PrepEstTime', 'PrepDiskSpace', 'PrepRamCap', 'PrepSkipBtn', 'PrepStartBtn',
        'UpdateCheckBtn', 'UpdateBanner', 'UpdateBannerTitle', 'UpdateBannerSub', 'UpdateProgressBar', 'UpdateNowBtn', 'UpdateNotesBtn', 'UpdateLaterBtn',
        'StatusStripGrid', 'GlanceGpuBtn', 'GlanceGpuVal', 'GlanceShaderBtn', 'GlanceShaderVal', 'GlanceRamBtn', 'GlanceRamVal', 'GlanceFpsBtn', 'GlanceFpsVal',
        'RenderScaleBox', 'ScaleGrid', 'ScaleMedium', 'ScaleHigh', 'FlipCoverChk', 'PipeLruCapChk', 'PipeLruCapReason',
        'PageSystem', 'ShaderCard', 'ShaderDot', 'ShaderPill', 'ShaderPillText', 'ShaderHashPill', 'ShaderHashText', 'ShaderTitle', 'ShaderDetail', 'PreloadBtn',
        'PageSaves', 'SavesPathText', 'BackupsPathText', 'SavesOpenBtn', 'BackupsOpenBtn', 'SavesInfoText', 'SavesImportFolderBtn', 'SavesImportZipBtn', 'SavesStatus', 'SavesOutput',
        'PageMods', 'ModsLoadToggle', 'ModsDisabledBanner', 'ModsFailBox', 'ModsFailTitle', 'ModsFailHost', 'ModsPathText', 'ModsOpenFolderBtn', 'ModsAddBtn', 'ModsRefreshBtn', 'ModsActionStatus', 'ModsCountText', 'ModsEmptyText', 'ModsListHost',
        'PageController', 'PadTitle', 'PadAbout', 'PadUnavailableBox', 'PadUnavailableText', 'PadSectionsHost', 'PadStatus',
        'SdkActions', 'DlssGet', 'FsrGet', 'VfgGet', 'Dlss5Actions', 'Dlss5Pick', 'Dlss5Open', 'D3d12Actions', 'D3d12Get',
        'SetShaderBox', 'SetShaderDot', 'SetShaderText', 'SetPreloadBtn', 'CloseOnPlayBox', 'CloseOnPlayChk',
        'LastRunCard', 'LastRunDot', 'LastRunTitle', 'LastRunDetail', 'LastRunReportBtn',
        'F1UnavailableBox', 'F1UnavailableText', 'F1RetryBtn', 'F1MirrorPanel', 'F1TabBar', 'F1SearchBox', 'F1SearchHint', 'F1SearchClear', 'F1SearchCount', 'F1SearchEmpty', 'F1PageAbout', 'F1SectionsHost', 'AdvancedExpander',
        'SetPath', 'SetList', 'SetName', 'SetValue', 'SetAdd', 'SetRemove', 'PasteBox', 'PasteAdd', 'SetReset', 'SetResetTitle', 'SetResetAbout', 'StrayBox', 'RepMake', 'RepCopy', 'RepText',
        'LinkLogs', 'LinkCache', 'LinkGuide', 'LinkKbm', 'GameBrowse', 'Card6Actions', 'Card6ApplyBtn', 'NvHeapActions', 'NvHeapFixBtn', 'DriverNoticeCard', 'DriverNoticeText', 'DriverDownloadBtn', 'DriverPlayAnywayBtn', 'DriverSuppressChk', 'StatusText', 'GameState')
    $need += @($SysRows | ForEach-Object { "Val$($_.Id)" }) + @($Modes | ForEach-Object { "Mode$($_.Id)" }) + @($Presets | ForEach-Object { $_.Id })
    $missing = @($need | Where-Object { -not $ui.ContainsKey($_) })
    & $check ($missing.Count -eq 0) "all $($need.Count) named elements found$(if ($missing.Count) { ": missing $($missing -join ', ')" })"
    & $check (@($Modes).Count -eq 9 -and (Test-Path -LiteralPath (Join-Path $repo 'PLAY_FRAMEGEN.cmd')) -and (Test-Path -LiteralPath (Join-Path $repo 'PLAY_16GB.cmd'))) '9 mode cards; PLAY_FRAMEGEN.cmd and PLAY_16GB.cmd are here'
    & $check ((Test-Path -LiteralPath (Join-Path $repo 'Get-NVIDIA-DLSS.cmd')) -and (Test-Path -LiteralPath (Join-Path $repo 'Get-AMD-FSR.cmd')) -and (Test-Path -LiteralPath (Join-Path $repo 'Get-D3D12.cmd'))) 'Get-NVIDIA-DLSS.cmd, Get-AMD-FSR.cmd, and Get-D3D12.cmd present'
    & $check ((Test-Path -LiteralPath (Join-Path $repo 'Fix-NVIDIA-ShaderHeap.cmd')) -and (Test-Path -LiteralPath (Join-Path $scripts 'fix-nvidia-shader-heap.ps1'))) 'Fix-NVIDIA-ShaderHeap.cmd and scripts\fix-nvidia-shader-heap.ps1 present'
    & $check ($window.Title -eq $script:LauncherTitle -and $ui.HeaderBrandText.Text -eq $script:XiaohuBrand -and (Test-Path -LiteralPath (Join-Path $repo 'Xiaohu-Launcher.cmd'))) "$($script:LauncherTitle) branding and Xiaohu-Launcher.cmd present"
    $hardcodedScripts = @(Find-HardcodedScriptVersions $repo)
    & $check ($hardcodedScripts.Count -eq 0) "no hard-coded v3.<digit> version strings in scripts or root .cmd files$(if ($hardcodedScripts.Count) { ": $($hardcodedScripts -join '; ')" })"
    # The controller's page buttons, once round from Play, and B in a question.
    $wasNav = @($PadNav | Where-Object { $ui[$_].IsChecked })[0]
    $ui.NavPlay.IsChecked = $true
    $round = @(foreach ($press in @('Next') * $PadNav.Count) { Invoke-PadAction $press; @($PadNav | Where-Object { $ui[$_].IsChecked })[0] })
    Invoke-PadAction 'Prev'
    & $check ((($round -join ',') -eq ((@($PadNav[1..($PadNav.Count - 1)]) + 'NavPlay') -join ',')) -and $ui.NavHelp.IsChecked -and $ui.PageHelp.Visibility -eq 'Visible') "controller: LB and RB go through the pages ($($round -join ','))"
    $ui.PrebuildOverlay.Visibility = 'Visible'
    Invoke-PadAction 'Next'
    $stays = $ui.NavHelp.IsChecked -and $ui.PrebuildOverlay.Visibility -eq 'Visible'
    Invoke-PadAction 'Back'
    & $check ($stays -and $ui.PrebuildOverlay.Visibility -eq 'Collapsed') 'controller: over a question only B counts, and closes it'
    $ui[$wasNav].IsChecked = $true
    $ascii = [IO.File]::ReadAllBytes($PSCommandPath) | Where-Object { $_ -gt 127 } | Select-Object -First 1
    & $check ($null -eq $ascii) 'this file is ASCII only'

    $tempRoot = if ($SelfTestTempRoot) { $SelfTestTempRoot } else { [IO.Path]::GetTempPath() }
    $tmp = Join-Path $tempRoot ('victory-launcher-selftest-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Force $tmp | Out-Null
    $realDir = $script:SettingsDir
    try {
        # What PLAY and Preload Shaders run.
        $c3 = Get-PlayCommand '3'; $c16 = Get-PlayCommand '16'; $cc = Get-PlayCommand '7' -Check
        $c3High = Get-PlayCommand '3' -RenderScale 'high'
        $c3FcOff = Get-PlayCommand '3' -FlipCover 'off'
        $cp3 = Get-PlayCommand '3' -Preload; $cp16 = Get-PlayCommand '16' -Preload
        & $check ($c3.Arguments -ceq "/c `"`"$(Join-Path $repo 'PLAY_FRAMEGEN.cmd')`" 3`"") "mode 3 runs: cmd $($c3.Arguments)"
        & $check ($c16.Arguments -ceq "/c `"`"$(Join-Path $repo 'PLAY_16GB.cmd')`"`"") "16 GB runs: cmd $($c16.Arguments)"
        & $check ($cc.Arguments -like '*PLAY_FRAMEGEN.cmd" check"') 'Check setup runs PLAY_FRAMEGEN.cmd check'
        & $check ($c3.ScaleValue -eq '0.58' -and $c3.Env['GTA6_RENDER_SCALE'] -eq '0.58' -and $c3High.ScaleValue -eq '0.75' -and $c3High.Env['GTA6_RENDER_SCALE'] -eq '0.75') 'Get-PlayCommand hands GTA6_RENDER_SCALE=0.58 for Medium and 0.75 for High'
        & $check ((-not $c3.Env.ContainsKey('XIAOHU_FLIP_COVER')) -and $c3FcOff.Env['XIAOHU_FLIP_COVER'] -eq '0') 'Get-PlayCommand leaves XIAOHU_FLIP_COVER unset when ticked and passes 0 when unticked'
        & $check ($cp3.Arguments -ceq "/c `"`"$(Join-Path $repo 'PLAY_FRAMEGEN.cmd')`" preload 3`"") "Preload Shaders (mode 3) runs: cmd $($cp3.Arguments)"
        & $check ($cp16.Arguments -ceq "/c `"`"$(Join-Path $repo 'PLAY_FRAMEGEN.cmd')`" preload 16`"") "Preload Shaders (16 GB) runs: cmd $($cp16.Arguments)"

        # Shader cache status states & preloaded-keys.txt multi-key dedup on a TEMP cache folder.
        . (Join-Path $scripts 'launch-checks.ps1')
        $cacheTmp = Join-Path $tmp 'shader-cache'
        $pipeTmp = Join-Path $cacheTmp 'pipelines'
        New-Item -ItemType Directory -Force $pipeTmp | Out-Null
        $kOff = 'a' * 64; $kOn = 'b' * 64; $kNew = 'c' * 64
        $stNone = Get-ShaderPreloadStatus -Hash $kOff -CacheDir $cacheTmp -LegacyHits 0
        & $check ($stNone.State -eq 'NotPreloaded' -and -not $stNone.LegacyWarm -and $stNone.Short -eq 'aaaaaaaa') 'shader status: NotPreloaded when preloaded-keys.txt missing'
        $stLegacy = Get-ShaderPreloadStatus -Hash $kOff -CacheDir $cacheTmp -LegacyHits 4
        & $check ($stLegacy.State -eq 'NotPreloaded' -and $stLegacy.LegacyWarm) 'shader status: LegacyWarm detected when pre-stamp disk entries match'
        $pkFile = Join-Path $pipeTmp 'preloaded-keys.txt'
        [IO.File]::WriteAllText($pkFile, "$kOff`r`n$($kOff.ToUpperInvariant())`r`nnot-a-key`r`n", (New-Object Text.UTF8Encoding($false)))
        $rk1 = @(Read-PreloadedShaderKeys $pkFile)
        & $check ($rk1.Count -eq 1 -and $rk1[0] -eq $kOff) 'preloaded-keys.txt read deduplicates and ignores malformed lines'
        $stOk = Get-ShaderPreloadStatus -Hash $kOff -CacheDir $cacheTmp
        & $check ($stOk.State -eq 'UpToDate' -and $stOk.Summary -like '*Preloaded & up to date*aaaaaaaa*') 'shader status: UpToDate when hash is recorded'
        $stChanged = Get-ShaderPreloadStatus -Hash $kOn -CacheDir $cacheTmp
        & $check ($stChanged.State -eq 'Changed' -and $stChanged.Detail -like '*Shaders changed since last preload*') 'shader status: Changed when older hash recorded but current absent'
        # Multi-key RT-OFF + RT-ON switching: both recorded -> neither nags.
        [IO.File]::WriteAllText($pkFile, "$kOff`n$kOn`n", (New-Object Text.UTF8Encoding($false)))
        $stBothOff = Get-ShaderPreloadStatus -Hash $kOff -CacheDir $cacheTmp
        $stBothOn = Get-ShaderPreloadStatus -Hash $kOn -CacheDir $cacheTmp
        $stThird = Get-ShaderPreloadStatus -Hash $kNew -CacheDir $cacheTmp
        & $check ($stBothOff.State -eq 'UpToDate' -and $stBothOn.State -eq 'UpToDate' -and $stThird.State -eq 'Changed') 'preloaded-keys.txt multi-key remembers both RT-OFF and RT-ON profiles'
        Show-ShaderStatus $stChanged
        & $check ($ui.ShaderPillText.Text -eq 'SHADERS CHANGED' -and $ui.ShaderHashText.Text -eq 'hash bbbbbbbb') 'UI updates to SHADERS CHANGED badge'
        Show-ShaderStatus $stOk
        & $check ($ui.ShaderPillText.Text -eq 'UP TO DATE' -and $ui.ShaderTitle.Text -like '*Preloaded & up to date*') 'UI updates to UP TO DATE badge'

        # NVIDIA shader heap status helper + UI states.
        $nvAmd = Get-NvidiaShaderHeapStatus -VictoryExe '' -GpuName 'AMD Radeon RX 7900 XTX'
        & $check (-not $nvAmd.Checked -and -not $nvAmd.IsNvidia -and -not $nvAmd.NeedsFix -and $nvAmd.HeapMB -eq 0) 'Get-NvidiaShaderHeapStatus skips non-NVIDIA GPUs immediately'
        Show-NvidiaHeapStatus $nvAmd $true
        & $check ($ui.ValNvHeap.Text -eq 'Not applicable' -and $ui.NvHeapActions.Visibility -eq 'Collapsed' -and -not $ui.NvHeapFixBtn.IsEnabled) 'UI hides/disables Fix Shader Heap button on AMD/Intel GPUs'
        $nv512 = ConvertFrom-NvidiaShaderHeapOutput "2026-12-05 INFO victory: loaded settings`nxiaohu.exe: in no profile, shader heap not set (the driver's 512 MiB)`nvictory.exe: in no profile, shader heap not set (the driver's 512 MiB)"
        & $check ($nv512.Checked -and $nv512.IsNvidia -and $nv512.NeedsFix -and $nv512.CanAutoFix -and $nv512.HeapTarget -eq 'Ours' -and $nv512.HeapMB -eq 512 -and $nv512.Detail -like '*512 MiB*Fix Shader Heap (2 GB)*') 'NVIDIA shader heap parser detects default 512 MiB and flags NeedsFix + CanAutoFix when unassigned'
        Show-NvidiaHeapStatus $nv512 $true
        & $check ($ui.ValNvHeap.Text -like '*512 MiB*' -and $ui.NvHeapActions.Visibility -eq 'Visible' -and $ui.NvHeapFixBtn.IsEnabled -and $ui.NvHeapFixBtn.Content -eq 'Fix Shader Heap (2 GB)') 'UI shows Fix Shader Heap (2 GB) button when NVIDIA heap is 512 MiB and unassigned'
        Show-NvidiaHeapStatus $nv512 $true 6144
        & $check ($ui.ValNvHeap.Text -like '*512 MiB*' -and $ui.NvHeapFixBtn.Content -eq 'Fix Shader Heap (1 GB)' -and $ui.NvHeapFixBtn.Tag -eq '1024') 'UI shows Fix Shader Heap (1 GB) and targets 1024 MiB on 6 GB cards'
        $nvExisting = ConvertFrom-NvidiaShaderHeapOutput "2026-12-05 INFO victory: loaded settings`nvictory.exe: profile `"The Culling`", matched application `"victory.exe`" (lookup `"E:\vt\bench-junc\target\release\victory.exe`"), shader heap not set (the driver's 512 MiB)"
        & $check ($nvExisting.Checked -and $nvExisting.NeedsFix -and -not $nvExisting.CanAutoFix -and $nvExisting.HeapTarget -eq 'Existing' -and $nvExisting.ProfileName -eq 'The Culling' -and $nvExisting.Detail -like '*The Culling*-AllowExistingProfile*') 'NVIDIA shader heap parser flags foreign profile as Existing (no silent auto-fix) with both choices'
        Show-NvidiaHeapStatus $nvExisting $true
        & $check ($ui.ValNvHeap.Text -like '*The Culling*' -and $ui.NvHeapActions.Visibility -eq 'Collapsed' -and -not $ui.NvHeapFixBtn.IsEnabled) 'UI names foreign NVIDIA profile and hides one-click button instead of silently failing'
        $nvByPath = ConvertFrom-NvidiaShaderHeapOutput "E:\vt\bench-junc\target\release\victory.exe: profile `"Custom Path Profile`", matched application `"E:\vt\bench-junc\target\release\victory.exe`" (lookup `"E:\vt\bench-junc\target\release\victory.exe`"), shader heap not set (the driver's 512 MiB)`nE:\vt\bench-junc\target\release\victory.exe: the basename lookup did not identify the same profile. ``nv-profile --mb`` uses basenames; check the application's path in NVIDIA Profile Inspector instead."
        & $check ($nvByPath.Checked -and $nvByPath.NeedsFix -and -not $nvByPath.CanAutoFix -and $nvByPath.HeapTarget -eq 'ByPath' -and $nvByPath.HeapMB -eq 512 -and $nvByPath.Detail -like '*NVIDIA Profile Inspector*') 'NVIDIA shader heap parser detects full-path junction mismatch as ByPath'
        Show-NvidiaHeapStatus $nvByPath $true
        & $check ($ui.ValNvHeap.Text -like '*full-path*' -and $ui.NvHeapActions.Visibility -eq 'Collapsed' -and -not $ui.NvHeapFixBtn.IsEnabled) 'UI flags full-path NVIDIA profile match and directs player to NVIDIA Profile Inspector'
        $nv2048 = ConvertFrom-NvidiaShaderHeapOutput "xiaohu.exe: profile `"Xiaohu (shader heap)`", shader heap 2048 MiB (0x80000000)`nvictory.exe: profile `"Xiaohu (shader heap)`", shader heap 2048 MiB (0x80000000)"
        & $check ($nv2048.Checked -and $nv2048.IsNvidia -and -not $nv2048.NeedsFix -and $nv2048.HeapMB -eq 2048) 'NVIDIA shader heap parser accepts 2048 MiB as fixed'
        Show-NvidiaHeapStatus $nv2048 $true
        & $check ($ui.ValNvHeap.Text -eq 'OK (2048 MiB)' -and $ui.NvHeapActions.Visibility -eq 'Collapsed' -and -not $ui.NvHeapFixBtn.IsEnabled) 'UI updates to OK (2048 MiB) and hides fix button once configured'
        $nv1024 = ConvertFrom-NvidiaShaderHeapOutput "victory.exe: profile `"Xiaohu (shader heap)`", shader heap 1024 MiB (0x40000000)"
        & $check ($nv1024.Checked -and -not $nv1024.NeedsFix -and $nv1024.HeapMB -eq 1024) 'NVIDIA shader heap parser accepts 1024 MiB as fixed'
        $nvLegacy = ConvertFrom-NvidiaShaderHeapOutput "victory.exe: profile `"Victory (shader heap)`", shader heap not set (the driver's 512 MiB)"
        & $check ($nvLegacy.Checked -and $nvLegacy.NeedsFix -and $nvLegacy.CanAutoFix -and $nvLegacy.HeapTarget -eq 'Ours') 'NVIDIA shader heap parser treats legacy Victory (shader heap) profile as ours'
        $nvMixed = ConvertFrom-NvidiaShaderHeapOutput "xiaohu.exe: profile `"Xiaohu (shader heap)`", shader heap 2048 MiB (0x80000000)`nvictory.exe: in no profile, shader heap not set (the driver's 512 MiB)"
        & $check ($nvMixed.Checked -and $nvMixed.NeedsFix -and $nvMixed.HeapMB -eq 512) 'NVIDIA shader heap parser flags NeedsFix when victory.exe is still at 512 MiB'
        $nvDx = ConvertFrom-NvidiaShaderHeapOutput "victory.exe: profile `"Xiaohu (shader heap)`", matched application `"victory.exe`" (lookup `"victory.exe`"), shader heap 2048 MiB (0x80000000), dxcache dir not set (driver default), dxcache cap not set (inherits global/driver default)"
        & $check ($nvDx.Checked -and -not $nvDx.NeedsFix -and $nvDx.HeapMB -eq 2048) 'NVIDIA shader heap parser reads only the heap part when the line goes on with the DXCache folder and cap'
        $nvDx512 = ConvertFrom-NvidiaShaderHeapOutput "victory.exe: in no profile, shader heap not set (the driver's 512 MiB), dxcache dir not set (driver default); lookup `"victory.exe`""
        & $check ($nvDx512.Checked -and $nvDx512.NeedsFix -and $nvDx512.HeapMB -eq 512) 'NVIDIA shader heap parser still flags 512 MiB on the longer no-profile line'
        $psBare = Format-PowerShellNvHeapCommand 'E:\vt\bench-junc\target\release\victory.exe' 2048 -AllowExistingProfile
        $psQuoted = Format-PowerShellNvHeapCommand "C:\My Games\O'Neil\victory.exe" 1024 -AllowExistingProfile
        & $check ($psBare -ceq 'E:\vt\bench-junc\target\release\victory.exe nv-profile --mb 2048 --allow-existing-profile' -and $psQuoted -ceq "& 'C:\My Games\O''Neil\victory.exe' nv-profile --mb 1024 --allow-existing-profile") 'Format-PowerShellNvHeapCommand quotes spaces/quotes and appends --allow-existing-profile'
        & $check ((Test-StablePathEnabled '1' '0') -and -not (Test-StablePathEnabled '0' '1') -and (Test-StablePathEnabled '' 'yes') -and -not (Test-StablePathEnabled '' '')) 'Test-StablePathEnabled reads XIAOHU_STABLE_PATH with VICTORY_STABLE_PATH fallback (XIAOHU_ wins)'
        $dxNone = @(Get-NvDxcacheProfileArgs (New-Object 'System.Collections.Specialized.OrderedDictionary' ([StringComparer]::OrdinalIgnoreCase)))
        $dxMap = New-Object 'System.Collections.Specialized.OrderedDictionary' ([StringComparer]::OrdinalIgnoreCase)
        $dxMap['XIAOHU_NV_DXCACHE_DIR'] = 'D:\NvCache'
        $dxMap['VICTORY_NV_DXCACHE_MB'] = 'unlimited'
        $dxPath = @(Get-NvDxcacheProfileArgs $dxMap)
        $dxMap['XIAOHU_NV_DXCACHE_DIR'] = 'Auto'
        $dxAuto = @(Get-NvDxcacheProfileArgs $dxMap)
        & $check ($dxNone.Count -eq 0 -and ($dxPath -join '|') -eq '--dxcache-dir|D:\NvCache|--dxcache-mb|unlimited' -and ($dxAuto -join '|') -eq '--isolate-dxcache|--dxcache-mb|unlimited') 'XIAOHU_NV_DXCACHE_DIR / _MB settings map to nv-profile arguments (unset adds nothing)'

        # 12 GB Series X profile decision in play-foxhound.ps1 (budget/VRAM range, Series X only, off switches, 8/10/16 GB unchanged).
        $pfSrc = [IO.File]::ReadAllText((Join-Path $scripts 'play-foxhound.ps1'))
        $mFn = [regex]::Match($pfSrc, '(?s)function Test-Card12Profile.*?# Whether Frame Generation is active')
        & $check ($mFn.Success) 'play-foxhound.ps1 exports Test-Card12Profile and Set-Card12Settings helpers'
        if ($mFn.Success) {
            Invoke-Expression ($mFn.Value -replace '# Whether Frame Generation is active$', '')
            & $check (Test-Card12Profile 12010 $false $false $false $false $false '') '12 GB Series X (12010 MB): 12 GB profile ON'
            & $check (-not (Test-Card12Profile 12010 $true $false $false $false $false '')) '12 GB Series S (12010 MB): 12 GB profile OFF'
            & $check (-not (Test-Card12Profile 16384 $false $false $false $false $false '')) '16 GB Series X (16384 MB): 12 GB profile OFF'
            & $check (-not (Test-Card12Profile 10240 $false $false $true $false $false '')) '10 GB Series X (10240 MB): 10 GB tier unchanged, 12 GB profile OFF'
            & $check (-not (Test-Card12Profile 8151 $false $true $false $false $false '')) '8 GB Series X (8151 MB): 8 GB tier unchanged, 12 GB profile OFF'
            & $check (-not (Test-Card12Profile 12010 $false $false $false $false $true '')) '-NoCard12GB turns 12 GB profile OFF'
            & $check (-not (Test-Card12Profile 12010 $false $false $false $true $true '')) '-NoCard12GB wins over -Card12GB'
            & $check (-not (Test-Card12Profile 12010 $false $false $false $false $false '0')) 'XIAOHU_CARD12_PROFILE=0 turns 12 GB profile OFF'
            & $check (Test-Card12Profile 16384 $false $false $false $true $false '') '-Card12GB forces 12 GB profile ON'
            $c12s = @{}
            Set-Card12Settings $c12s $true
            & $check ($c12s.VICTORY_WINDOWS_BAR_MB -eq '256') 'Set-Card12Settings sets 256 MiB BAR window cap without clobbering overrides'
        }

        # Driver advice notice UI states (Win10 ask vs dismissed vs version change vs Win11 soft).
        $advAsk = Get-NvidiaDriverAdvice 19045 'NVIDIA GeForce RTX 5080' '32.0.16.1088'
        $advAskNewerOld = Get-NvidiaDriverAdvice 19045 'NVIDIA GeForce RTX 5080' '612.00'
        $advSoft = Get-NvidiaDriverAdvice 22631 'NVIDIA GeForce RTX 5080' '32.0.16.1088'
        Show-DriverAdvice $advAsk @{}
        & $check ($ui.DriverNoticeCard.Visibility -eq 'Visible' -and $ui.DriverNoticeText.Text -ceq $advAsk.NoticeText -and $ui.PlayBtn.IsEnabled) 'UI shows Windows 10 driver notice above Play while keeping Play enabled'
        Show-DriverAdvice $advAsk @{ driver_notice_dismissed_version = '610.88' }
        & $check ($ui.DriverNoticeCard.Visibility -eq 'Collapsed') 'UI hides Windows 10 driver notice when dismissed for 610.88 in launcher.ini'
        Show-DriverAdvice $advAskNewerOld @{ driver_notice_dismissed_version = '610.88' }
        & $check ($ui.DriverNoticeCard.Visibility -eq 'Visible' -and $ui.DriverNoticeText.Text -like '*612.00*') 'UI brings back Windows 10 driver notice when driver version changes'
        Show-DriverAdvice $advSoft @{}
        & $check ($ui.DriverNoticeCard.Visibility -eq 'Collapsed') 'UI keeps notice above Play collapsed for Windows 11 soft readiness line'

        # Window icon, Close-while-playing checkbox, and Last-run result banner UI states.
        & $check ($null -ne $window.Icon) 'WPF window Icon is populated from assets\xiaohu.ico'
        & $check ([bool]$ui.CloseOnPlayChk.IsChecked) 'Close the launcher while playing checkbox defaults to checked'
        Show-LastRunSummary @{ HasRun = $true; Kind = 'ok'; ExitCode = 0; Title = 'Last run ended normally.'; Detail = 'Ended 12:00.' }
        & $check ($ui.LastRunCard.Visibility -eq 'Visible' -and $ui.LastRunTitle.Text -ceq 'Last run ended normally.' -and $ui.LastRunReportBtn.Content -ceq 'Report of the last run') 'UI shows LastRunCard with Report of the last run button for normal exit'
        Show-LastRunSummary @{ HasRun = $true; Kind = 'crash'; ExitCode = 3; Title = 'Last run crashed with code 3.'; Detail = 'Ended 12:05.' }
        & $check ($ui.LastRunCard.Visibility -eq 'Visible' -and $ui.LastRunTitle.Text -ceq 'Last run crashed with code 3.') 'UI shows LastRunCard with crash exit code'
        Show-LastRunSummary $null
        & $check ($ui.LastRunCard.Visibility -eq 'Collapsed') 'UI collapses LastRunCard when no last run summary is present'

        # victory-settings.txt round trip on a TEMP folder.
        $script:SettingsDir = $tmp
        $sp = Get-SettingsPath
        & $check ([IO.Path]::GetFileName($sp) -ceq 'victory-settings.txt' -and [IO.Path]::GetDirectoryName($sp) -eq $tmp) "settings path: $sp"
        & $check ([IO.Path]::GetDirectoryName((Join-Path $realDir $SettingsName)) -eq $repo) "the real file's place is PLAY_FRAMEGEN.cmd's folder: $(Join-Path $realDir $SettingsName)"
        $bom = [byte[]](0xEF, 0xBB, 0xBF)
        $body = "# Saved by the F1 menu; applied over the play settings at every start (an empty value: unset).`r`nVICTORY_MENU_DLSS=quality`r`nVICTORY_MENU_FRAMEGEN=2`nVICTORY_WATER_LIGHT=0`r`nVICTORY_EMPTY=`r`n  VICTORY_SPACED = 5 `r`nvictory_lower=1`r`nVICTORY_DUP=1`r`nVICTORY_DUP=2`r`nnot a setting line`r`n"
        [IO.File]::WriteAllBytes($sp, [byte[]]($bom + [Text.Encoding]::UTF8.GetBytes($body)))
        $info = @{}
        $en = Read-SettingsFile $sp $info
        & $check ($info.Bom -and $en.Count -eq 10 -and @($en | Where-Object Kind -eq 'setting').Count -eq 8) "read: BOM seen, 10 lines, 8 settings (got $($en.Count) / $(@($en | Where-Object Kind -eq 'setting').Count))"
        & $check (($en | Where-Object Name -eq 'VICTORY_MENU_DLSS').Value -eq 'quality' -and ($en | Where-Object Name -eq 'VICTORY_SPACED').Value -eq '5') 'read: values trimmed, as play-foxhound.ps1 takes them'
        [void](Set-SettingEntry $en 'VICTORY_NEW' '7')
        [void](Set-SettingEntry $en 'victory_water_light' '1')
        [void](Set-SettingEntry $en 'VICTORY_DUP' '3')
        [void](Set-SettingEntry $en 'VICTORY_UNSET' '')
        $pasteXiaohu = ConvertFrom-PastedLines "XIAOHU_HDR=1`r`nXIAOHU_PIPELINE_WAIT_MS=8`r`nFOO=1"
        & $check ($pasteXiaohu.Good.Count -eq 2 -and $pasteXiaohu.Bad.Count -eq 1) 'paste check accepts XIAOHU_* switches alongside VICTORY_*'
        $paste = ConvertFrom-PastedLines "VICTORY_A=1`r`nset VICTORY_B=2`r`n`$env:VICTORY_C='3'`r`nvictory_d=4`r`nVICTORY_E=`"x y`"`r`nFOO=1`r`nVICTORY_F`r`n# a comment`r`nVICTORY G=1`r`n`r`nset `"VICTORY_H=8`"`r`nVICTORY_I="
        & $check ($paste.Good.Count -eq 7 -and $paste.Bad.Count -eq 3 -and $paste.Skipped -eq 1) "paste check: 7 good, 3 bad, 1 comment (got $($paste.Good.Count) / $($paste.Bad.Count) / $($paste.Skipped))"
        foreach ($b in $paste.Bad) { Write-Host "     not taken: line $($b.Line) '$($b.Text)': $($b.Why)" }
        foreach ($g in $paste.Good) { [void](Set-SettingEntry $en $g.Name $g.Value) }
        [void](Remove-SettingEntry $en '  VICTORY_SPACED = 5 ' 'VICTORY_SPACED')
        Write-SettingsFile $sp $en
        $bytes = [IO.File]::ReadAllBytes($sp)
        $text = [Text.Encoding]::UTF8.GetString($bytes)
        & $check (-not ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF)) 'written without a byte-order mark'
        & $check (($text -replace "`r`n", '') -notmatch "[`r`n]" -and $text.EndsWith("`r`n")) 'written with CRLF line ends only'
        $lines = $text -split "`r`n"
        foreach ($want in @('# Saved by the F1 menu; applied over the play settings at every start (an empty value: unset).', 'VICTORY_MENU_DLSS=quality', 'VICTORY_MENU_FRAMEGEN=2',
                'VICTORY_EMPTY=', 'victory_lower=1', 'not a setting line', 'VICTORY_WATER_LIGHT=1', 'VICTORY_DUP=3', 'VICTORY_NEW=7', 'VICTORY_UNSET=', 'VICTORY_A=1', 'VICTORY_B=2',
                'VICTORY_C=3', 'VICTORY_D=4', 'VICTORY_E=x y', 'VICTORY_H=8', 'VICTORY_I=')) {
            & $check ($lines -ccontains $want) "line kept/written: $want"
        }
        & $check (@($lines | Where-Object { $_ -match '^VICTORY_DUP=' }).Count -eq 1 -and -not ($lines -match 'VICTORY_SPACED')) 'duplicate name left once; removed line gone'
        # As play-foxhound.ps1 reads it (its loop, Get-Content and its pattern).
        $menu = [ordered]@{}
        foreach ($line in Get-Content -LiteralPath $sp) { if ($line -match '^\s*((?:VICTORY|XIAOHU)_[A-Z0-9_]+)\s*=(.*)$') { $menu[$Matches[1]] = $Matches[2].Trim() } }
        & $check ($menu['VICTORY_MENU_DLSS'] -eq 'quality' -and $menu['VICTORY_WATER_LIGHT'] -eq '1' -and $menu.Contains('VICTORY_EMPTY') -and $menu['VICTORY_EMPTY'] -eq '' -and $menu['VICTORY_NEW'] -eq '7' -and $menu['VICTORY_E'] -eq 'x y') 'play-foxhound.ps1 reads back what was written (an empty value stays an unset)'
        $threw = $false
        try { Write-SettingsFile (Join-Path $tmp 'victory-settings.txt.txt') $en } catch { $threw = $true }
        & $check $threw 'refuses to write any other name (victory-settings.txt.txt)'
        & $check (-not (Test-Path -LiteralPath (Join-Path $tmp 'victory-settings.txt.txt')) -and -not (Test-Path -LiteralPath (Join-Path $tmp 'victory-settings.launcher-tmp.txt'))) 'no .txt.txt and no temporary file left'
        # A tester's victory-settings.txt.txt: found, its lines moved in, renamed.
        [IO.File]::WriteAllText((Join-Path $tmp 'victory-settings.txt.txt'), "VICTORY_STRAY=1`r`n")
        $stray = @(Find-StraySettings $tmp)
        & $check ($stray.Count -eq 1) 'a victory-settings.txt.txt is found'
        $moved = Merge-StraySettings $tmp $stray
        $after = Read-SettingsFile $sp
        & $check ($moved -eq 1 -and ($after | Where-Object Name -eq 'VICTORY_STRAY').Value -eq '1' -and -not (Test-Path -LiteralPath (Join-Path $tmp 'victory-settings.txt.txt'))) 'its line moved into victory-settings.txt; it is renamed'
        # The window's list from this file.
        Update-SettingsUi
        $shown = @($ui.SetList.ItemsSource).Count
        & $check ($shown -eq @($after | Where-Object Kind -eq 'setting').Count -and $ui.SetPath.Text -eq $sp) "Settings page lists the file's $shown setting lines"
        # Reset: a backup first, then a file without lines.
        $before = (Get-FileHash -LiteralPath $sp).Hash
        $backup = (Reset-SettingsFile $sp).Settings
        & $check ($backup -and (Test-Path -LiteralPath $backup) -and (Get-FileHash -LiteralPath $backup).Hash -eq $before -and @(Read-SettingsFile $sp | Where-Object Kind -eq 'setting').Count -eq 0 -and [IO.Path]::GetFileName($backup) -like 'victory-settings.backup-*.txt') "reset backs up first ($([IO.Path]::GetFileName($backup))), then clears the file"
        & $check (@(Get-ChildItem -LiteralPath $tmp -File | Where-Object { $_.Name -like '*.txt.txt' }).Count -eq 0) 'never a .txt.txt in the folder'
        # A real file, if there is one: a TEMP copy read and written back loses nothing.
        $real = Join-Path $realDir $SettingsName
        if (Test-Path -LiteralPath $real) {
            $copyDir = Join-Path $tmp 'real'; New-Item -ItemType Directory -Force $copyDir | Out-Null
            $copy = Join-Path $copyDir $SettingsName
            Copy-Item -LiteralPath $real -Destination $copy
            $a = Read-SettingsFile $copy; Write-SettingsFile $copy $a; $b = Read-SettingsFile $copy
            & $check ((($a | ForEach-Object { $_.Raw }) -join "`n") -ceq (($b | ForEach-Object { $_.Raw }) -join "`n")) "this folder's victory-settings.txt ($(@($a | Where-Object Kind -eq 'setting').Count) settings), copied to TEMP, survives a write unchanged"
            $script:SettingsDir = $copyDir
            Update-SettingsUi
        } else { Write-Host 'ok: (no victory-settings.txt in this folder: the real-file copy test is left out)' }
        # launcher.ini and game_dir.txt.
        Write-LauncherIni $tmp @{ mode = '7' }
        $iniBytes = [IO.File]::ReadAllBytes((Join-Path $tmp 'launcher.ini'))
        & $check ((Read-LauncherIni $tmp)['mode'] -eq '7' -and $iniBytes[0] -ne 0xEF) 'launcher.ini keeps the mode (no byte-order mark)'
        & $check ((Get-SavedRenderScale $tmp) -eq 'medium') 'launcher.ini defaults render_scale to medium when absent'
        $null = Set-SavedRenderScale $tmp 'high'
        & $check ((Get-SavedRenderScale $tmp) -eq 'high' -and (Read-LauncherIni $tmp)['mode'] -eq '7') 'launcher.ini saves render_scale=high while keeping mode=7'
        Write-LauncherIni $tmp @{ mode = '7'; render_scale = 'not-a-scale' }
        & $check ((Get-SavedRenderScale $tmp) -eq 'medium') 'launcher.ini unknown render_scale falls back to medium'
        Select-RenderScale 'high'
        & $check ($script:RenderScale -eq 'high' -and $ui.ScaleHigh.IsChecked -and $ui.PlaySummary.Text -like '*Render scale: High (0.75)*') 'UI selects High render scale and updates PLAY summary'
        Select-RenderScale 'medium'
        & $check ($script:RenderScale -eq 'medium' -and $ui.ScaleMedium.IsChecked -and $ui.PlaySummary.Text -like '*Render scale: Medium (0.58)*') 'UI selects Medium render scale and updates PLAY summary'
        & $check ((Get-SavedFlipCover $tmp) -eq 'on') 'launcher.ini defaults flip_cover to on when absent'
        $null = Set-SavedFlipCover $tmp 'off'
        & $check ((Get-SavedFlipCover $tmp) -eq 'off' -and (Read-LauncherIni $tmp)['mode'] -eq '7') 'launcher.ini saves flip_cover=off while keeping mode=7'
        Select-FlipCover 'off'
        & $check ($script:FlipCover -eq 'off' -and (-not $ui.FlipCoverChk.IsChecked)) 'UI unticks FlipCoverChk'
        Select-FlipCover 'on'
        & $check ($script:FlipCover -eq 'on' -and $ui.FlipCoverChk.IsChecked) 'UI ticks FlipCoverChk'
        # Pipeline LRU cap checkbox: default off, on/off when NVIDIA+SSD, greyed out with reason when non-NVIDIA or non-SSD.
        & $check ((Get-SavedPipelineLruCap $tmp) -eq 'off') 'launcher.ini defaults pipeline_lru_cap to off when absent'
        $null = Set-SavedPipelineLruCap $tmp 'on'
        & $check ((Get-SavedPipelineLruCap $tmp) -eq 'on' -and (Read-LauncherIni $tmp)['mode'] -eq '7') 'launcher.ini saves pipeline_lru_cap=on while keeping mode=7'
        $eligOk = Get-PipelineLruCapEligibility -GpuName 'NVIDIA GeForce RTX 4070' -CacheSsd @{ IsSsd = $true; Reason = 'SSD' }
        Update-PipelineLruCapUi $eligOk
        Select-PipelineLruCap 'off'
        & $check ($ui.PipeLruCapChk.IsEnabled -and (-not $ui.PipeLruCapChk.IsChecked) -and $ui.PipeLruCapReason.Visibility -eq 'Collapsed') 'PipeLruCapChk enabled and unticked (off) on NVIDIA + SSD'
        Select-PipelineLruCap 'on'
        & $check ($ui.PipeLruCapChk.IsEnabled -and $ui.PipeLruCapChk.IsChecked -and $ui.PipeLruCapReason.Visibility -eq 'Collapsed') 'PipeLruCapChk ticks on for NVIDIA + SSD'
        $eligHdd = Get-PipelineLruCapEligibility -GpuName 'NVIDIA GeForce RTX 3070' -CacheSsd @{ IsSsd = $false; Reason = 'hard disk (seek penalty)' }
        Update-PipelineLruCapUi $eligHdd
        & $check ((-not $ui.PipeLruCapChk.IsEnabled) -and (-not $ui.PipeLruCapChk.IsChecked) -and $ui.PipeLruCapReason.Visibility -eq 'Visible' -and $ui.PipeLruCapReason.Text -like '*SSD*') 'PipeLruCapChk greyed out with SSD reason when cache is on a hard disk'
        $eligAmd = Get-PipelineLruCapEligibility -GpuName 'AMD Radeon RX 7900 XTX' -CacheSsd @{ IsSsd = $true; Reason = 'SSD' }
        Update-PipelineLruCapUi $eligAmd
        & $check ((-not $ui.PipeLruCapChk.IsEnabled) -and (-not $ui.PipeLruCapChk.IsChecked) -and $ui.PipeLruCapReason.Visibility -eq 'Visible' -and $ui.PipeLruCapReason.Text -like '*NVIDIA*') 'PipeLruCapChk greyed out with NVIDIA reason on non-NVIDIA card'
        Update-PipelineLruCapUi $eligOk
        Select-PipelineLruCap 'off'
        Write-LauncherIni $tmp @{ mode = '7' }
        $fake = Join-Path $tmp 'Fake Game [Repack]'; New-Item -ItemType Directory -Force $fake | Out-Null
        & $check (-not (Test-GameDir $fake)) 'an empty folder is not a game folder'
        foreach ($f in 'game_scarlett_master.exe', 'shaders.rpf') { [IO.File]::WriteAllText((Join-Path $fake $f), '') }
        $saved = Save-GameDir $tmp $fake
        # "Prepare shaders now" with a program that ends at once: its reason comes back, in its own letters.
        $peEnv = @{ VICTORY_EXE = $env:VICTORY_EXE; VICTORY_HOME = $env:VICTORY_HOME; XIAOHU_STABLE_PATH = $env:XIAOHU_STABLE_PATH }
        $peWas = @($script:Readings, $script:ShaderStatus)
        $peWord = -join [char[]](0x418, 0x433, 0x440, 0x430)
        try {
            $env:VICTORY_EXE = Join-Path $tmp 'ends.cmd'; $env:VICTORY_HOME = Join-Path $tmp 'home'; $env:XIAOHU_STABLE_PATH = '0'
            [IO.File]::WriteAllText((Join-Path $tmp 'ends.txt'), "Error: opening the game archive`r`n`r`nCaused by:`r`n    reading $peWord\shaders.rpf`r`n", (New-Object Text.UTF8Encoding($false)))
            [IO.File]::WriteAllText($env:VICTORY_EXE, "@type `"%~dp0ends.txt`" 1>&2`r`n@exit /b 1`r`n")
            $script:ShaderStatus = @{ CacheDir = (Join-Path $tmp 'cache') }
            $peGot = @(foreach ($avx in 'yes', 'no') {
                    $script:Readings = @{ GameDir = $fake; Avx2 = $avx; GpuName = '' }
                    Start-PrepareShadersOverlay
                    $peUntil = (Get-Date).AddSeconds(20)
                    while ($script:PbProc -and (Get-Date) -lt $peUntil) {
                        $peFrame = New-Object Windows.Threading.DispatcherFrame
                        $peStop = New-Object Windows.Threading.DispatcherTimer; $peStop.Interval = [TimeSpan]::FromMilliseconds(100)
                        $peStop.Add_Tick({ $peStop.Stop(); $peFrame.Continue = $false }); $peStop.Start()
                        [Windows.Threading.Dispatcher]::PushFrame($peFrame)
                    }
                    $ui.StatusText.Text
                })
            $peLog = @(Get-ChildItem -LiteralPath (Join-Path $env:VICTORY_HOME 'logs') -File -ErrorAction SilentlyContinue | ForEach-Object { [IO.File]::ReadAllText($_.FullName) }) -join ''
        } finally {
            foreach ($n in $peEnv.Keys) { [Environment]::SetEnvironmentVariable($n, $peEnv[$n]) }
            $script:Readings = $peWas[0]; $script:ShaderStatus = $peWas[1]
        }
        & $check ($peGot[0] -like "*opening the game archive: reading $peWord\shaders.rpf" -and $peGot[1] -ceq (Get-StartText 'no_avx2') -and $peLog -like '*opening the game archive*' -and $ui.PrebuildOverlay.Visibility -eq 'Collapsed') "a shader preparation that fails says why in the window and in its log (got '$($peGot -join "' / '")')"
        $gd = [IO.File]::ReadAllBytes((Join-Path $tmp 'game_dir.txt'))
        & $check ($saved -eq $fake -and [Text.Encoding]::UTF8.GetString($gd) -ceq $fake -and $gd[0] -ne 0xEF) 'Browse saves game_dir.txt as play-gta6-framegen.ps1 does (the path, UTF-8, no BOM)'
        # (Gone before the real readings: the drive search would find it, as PowerShell 7 has a Temp: drive.)
        Remove-Item -LiteralPath $fake -Recurse -Force
    } finally {
        $script:SettingsDir = $tmp
    }

    # The real readings into the panels (read-only against settings files so Initialize-Window cannot migrate/write real files).
    $prevReadOnly = $script:ReadOnlyMode
    $script:ReadOnlyMode = $true
    try {
        Initialize-Window
        $done = Wait-Background 180
    } finally {
        $script:ReadOnlyMode = $prevReadOnly
        $script:SettingsDir = $realDir
    }
    try {
        # The Controller tab: rows of its own, kept current with the file, and none of them in the Settings tab.
        $padDir = Join-Path $tmp 'controller-tab'
        New-Item -ItemType Directory -Force $padDir | Out-Null
        $script:SettingsDir = $padDir
        $schemaBefore = $script:F1Schema
        try {
            $script:F1Schema = ConvertFrom-F1SchemaJson (Get-SelfTestSchemaFixture)
            Build-F1SettingsUi (Read-SettingsFile (Get-SettingsPath))
            & $check (@($ui.F1TabBar.Children | Where-Object { [string]$_.Tag -eq 'controller' }).Count -eq 0) 'the Settings tab leaves the controller page to its own tab'
            Show-Page 'Controller'
            & $check ($ui.PageController.Visibility -eq 'Visible' -and $ui.PadUnavailableBox.Visibility -eq 'Collapsed' -and $ui.PadSectionsHost.Children.Count -eq 3 -and $script:PadControls.Count -eq 5) "the Controller tab shows its rows ($($script:PadControls.Count) in $($ui.PadSectionsHost.Children.Count) cards)"
            $padCombo = $script:PadControls['bind_a'][0].Control
            for ($pi = 0; $pi -lt $padCombo.Items.Count; $pi++) { if ($padCombo.Items[$pi].Tag.Id -eq 'pad:b') { $padCombo.SelectedIndex = $pi } }
            $padText = [IO.File]::ReadAllText((Get-SettingsPath))
            & $check ($padText -like '*XIAOHU_PAD_BIND_A=pad:b*' -and $ui.PadStatus.Text -like '*saved to*') 'a choice in the Controller tab is written to victory-settings.txt'
            [IO.File]::WriteAllText((Get-SettingsPath), "XIAOHU_PAD_LEFT_SENS=150`r`n", (New-Object Text.UTF8Encoding($false)))
            $script:SetStamp = ''
            Update-SettingsUi
            & $check ($script:PadControls['pad_left_sens'][0].Control.SelectedItem.Tag.Id -eq '150' -and $padCombo.SelectedItem.Tag.Id -eq 'default') 'the Controller tab follows the file'
            Show-Page 'Play'
            [void](Wait-Background 60)
        } finally {
            $script:F1Schema = $schemaBefore
            $script:F1Model = $null
            $script:PadBuilt = $false
        }
    } finally {
        $script:SettingsDir = $realDir
    }
    & $check ($done -and $null -ne $script:Readings) "This PC read in the background (status bar: $($ui.StatusText.Text))"
    foreach ($r in $SysRows) {
        $v = $ui["Val$($r.Id)"].Text; $s = $ui["Sub$($r.Id)"].Text
        & $check ($v -and $v -ne 'reading...') ("{0,-24} {1}{2}" -f $r.Label, $v, $(if ($s) { "  ($s)" }))
    }
    & $check ($ui.VersionText.Text -and $ui.VersionText.Text -ne 'reading version...') "version: $($ui.VersionText.Text)"
    & $check ($script:Recommended -eq (Get-RecommendedMode $script:Readings.RamMB $script:Readings.GpuName $script:Readings.CardMB $script:Readings.PhysicalCores) -and $ui.RecTitle.Text -ne 'Reading this PC...') "recommended: $($ui.RecTitle.Text) -- $($ui.RecWhy.Text)"
    & $check ($ModeIds -contains $script:Mode -and $ui["Mode$($script:Mode)"].IsChecked) "mode card selected: $($script:Mode)"
    & $check ($null -ne $script:ShaderStatus -and $ui.ShaderTitle.Text -ne 'Checking shader cache...') "shader cache status: $($ui.ShaderPillText.Text) -- $($ui.ShaderTitle.Text)"
    foreach ($l in @($ui.CheckList.ItemsSource | Where-Object { $_ })) { Write-Host "     check: $l" }

    if (-not $NoReport) {
        if (Test-Path -LiteralPath (Join-Path $scripts 'report.ps1') -PathType Leaf) {
            Start-Report -NoSave
            $done = Wait-Background 260
            & $check ($done -and $ui.RepText.Text.Trim().Length -gt 0) "report made by scripts\report.ps1 ($(@($ui.RepText.Text -split "`r?`n").Count) lines; -NoSave: no file, no clipboard; $($ui.RepStatus.Text))"
        } else {
            Write-Host 'ok: (scripts\report.ps1 not present in this tree yet: report self-test skipped)'
        }
    }

    if ($Preview) {
        try {
            $w = [double]1200; $h = [double]800
            if ($PreviewSize -match '^(\d+)x(\d+)$') { $w = [double]$Matches[1]; $h = [double]$Matches[2] }
            $root = $window.Content
            $window.Content = $null
            $ui["Nav$PreviewPage"].IsChecked = $true
            if ($PreviewRenderScale) {
                Select-Mode '3'
                Select-RenderScale $PreviewRenderScale
            }
            if ($PreviewFlipCover) {
                Select-FlipCover $PreviewFlipCover
            }
            Update-Layout ($w - 220 - 2)
            $root.Measure((New-Object Windows.Size($w, $h)))
            $root.Arrange((New-Object Windows.Rect(0, 0, $w, $h)))
            $root.UpdateLayout()
            $scale = 1.5
            $dpi = 96 * $scale
            $bmp = [Windows.Media.Imaging.RenderTargetBitmap]::new([int]($w * $scale), [int]($h * $scale), $dpi, $dpi, [Windows.Media.PixelFormats]::Pbgra32)
            $bmp.Render($root)
            $enc = New-Object Windows.Media.Imaging.PngBitmapEncoder
            $enc.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($bmp))
            $fs = [IO.File]::Create($Preview)
            try { $enc.Save($fs) } finally { $fs.Dispose() }
            & $check ((Get-Item -LiteralPath $Preview).Length -gt 10000) "preview rendered off-screen: $Preview"
        } catch { & $check $false "preview: $($_.Exception.Message)" }
    }
    try { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue } catch { }
    $realStampsAfter = Get-RealSettingsWatchStamps $repo
    $stampDiffs = Compare-RealSettingsWatchStamps $realStampsBefore $realStampsAfter
    & $check ($stampDiffs.Count -eq 0) ("real profile and repo settings files untouched during self-test" + $(if ($stampDiffs.Count) { ": $($stampDiffs -join '; ')" } else { '' }))
    if ($fails.Count) { Write-Host "self-test: $($fails.Count) FAILED"; exit 1 }
    Write-Host 'self-test: ok'
    exit 0
}

# ---- Off-screen snapshot mode (never shows any window or popup) -------------------------------------------------

function Invoke-UiPump {
    $frame = New-Object Windows.Threading.DispatcherFrame
    $cb = [Windows.Threading.DispatcherOperationCallback]{ param($f) $f.Continue = $false; $null }
    [void][Windows.Threading.Dispatcher]::CurrentDispatcher.BeginInvoke([Windows.Threading.DispatcherPriority]::ContextIdle, $cb, $frame)
    [Windows.Threading.Dispatcher]::PushFrame($frame)
}

function Invoke-ForceVisualTemplates($RootNode) {
    if ($null -eq $RootNode) { return }
    $seen = New-Object 'System.Collections.Generic.HashSet[int]'
    $stack = New-Object 'System.Collections.Generic.Stack[object]'
    $stack.Push($RootNode)
    while ($stack.Count -gt 0) {
        $node = $stack.Pop()
        if ($null -eq $node) { continue }
        $hc = [Runtime.CompilerServices.RuntimeHelpers]::GetHashCode($node)
        if (-not $seen.Add($hc)) { continue }
        if ($node -is [Windows.UIElement] -and $node.Visibility -eq [Windows.Visibility]::Collapsed) { continue }
        if ($node -is [Windows.Controls.Control]) {
            try { [void]$node.ApplyTemplate() } catch { }
        }
        if ($node -is [Windows.Media.Visual] -or $node -is [Windows.Media.Media3D.Visual3D]) {
            $vCount = 0
            try { $vCount = [Windows.Media.VisualTreeHelper]::GetChildrenCount($node) } catch { $vCount = 0 }
            for ($i = 0; $i -lt $vCount; $i++) {
                $stack.Push([Windows.Media.VisualTreeHelper]::GetChild($node, $i))
            }
        }
        if ($node -is [Windows.DependencyObject]) {
            try {
                foreach ($child in [Windows.LogicalTreeHelper]::GetChildren($node)) {
                    if ($child -is [Windows.DependencyObject]) {
                        $stack.Push($child)
                    }
                }
            } catch { }
        }
    }
}

function Save-VisualToPng($Visual, [double]$Width, [double]$Height, [double]$Scale, [string]$OutPath) {
    $Visual.Measure((New-Object Windows.Size($Width, $Height)))
    $Visual.Arrange((New-Object Windows.Rect(0, 0, $Width, $Height)))
    $Visual.UpdateLayout()
    Invoke-ForceVisualTemplates $Visual
    Invoke-UiPump
    $Visual.Measure((New-Object Windows.Size($Width, $Height)))
    $Visual.Arrange((New-Object Windows.Rect(0, 0, $Width, $Height)))
    $Visual.UpdateLayout()
    Invoke-UiPump

    $dpi = 96.0 * $Scale
    $pxW = [int][Math]::Max(1, [Math]::Round($Width * $Scale))
    $pxH = [int][Math]::Max(1, [Math]::Round($Height * $Scale))
    $bmp = New-Object Windows.Media.Imaging.RenderTargetBitmap($pxW, $pxH, $dpi, $dpi, [Windows.Media.PixelFormats]::Pbgra32)
    $bmp.Render($Visual)
    $enc = New-Object Windows.Media.Imaging.PngBitmapEncoder
    $enc.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($bmp))
    $fs = [IO.File]::Create($OutPath)
    try { $enc.Save($fs) } finally { $fs.Dispose() }
    $len = (Get-Item -LiteralPath $OutPath).Length
    Write-Host ("snapshot: {0} ({1}x{2} px @ {3:0.##}x, {4} bytes)" -f [IO.Path]::GetFileName($OutPath), $pxW, $pxH, $Scale, $len)
}

function Save-ScrollableSnapshot($Root, $ScrollViewer, [double]$W, [double]$H, [double]$Scale, [string]$Dir, [string]$BaseName, [int]$MaxPxHeight = 14000) {
    $ScrollViewer.ScrollToVerticalOffset(0)
    $Root.Measure((New-Object Windows.Size($W, $H)))
    $Root.Arrange((New-Object Windows.Rect(0, 0, $W, $H)))
    $Root.UpdateLayout()
    Invoke-ForceVisualTemplates $Root
    Invoke-UiPump
    $Root.UpdateLayout()

    $extH = [double]$ScrollViewer.ExtentHeight
    $vpH = [double]$ScrollViewer.ViewportHeight
    $maxScroll = [double]$ScrollViewer.ScrollableHeight
    $outMain = Join-Path $Dir "$BaseName.png"

    if ($extH -gt ($vpH + 2.0) -and $vpH -gt 0) {
        $fullH = [Math]::Ceiling($H + ($extH - $vpH) + 12.0)
        if (($fullH * $Scale) -le $MaxPxHeight) {
            Save-VisualToPng $Root $W $fullH $Scale $outMain
        } else {
            # Very tall page: capture top viewport as main image, then paged scroll steps through exact ScrollableHeight.
            Save-VisualToPng $Root $W $H $Scale $outMain
            $step = [Math]::Max(120.0, [Math]::Floor($vpH * 0.85))
            $part = 1
            $off = 0.0
            while ($true) {
                $ScrollViewer.ScrollToVerticalOffset($off)
                $Root.UpdateLayout()
                Invoke-UiPump
                $partPath = Join-Path $Dir ("{0}-p{1}.png" -f $BaseName, $part)
                Save-VisualToPng $Root $W $H $Scale $partPath
                if ($off -ge ($maxScroll - 0.5)) { break }
                $off = [Math]::Min($maxScroll, $off + $step)
                $part++
                if ($part -gt 20) { break }
            }
        }
        # Also verify the ScrollViewer can scroll all the way to its end at viewport height.
        $Root.Measure((New-Object Windows.Size($W, $H)))
        $Root.Arrange((New-Object Windows.Rect(0, 0, $W, $H)))
        $Root.UpdateLayout()
        $ScrollViewer.ScrollToVerticalOffset($maxScroll)
        $Root.UpdateLayout()
        Invoke-UiPump
        $reached = [double]$ScrollViewer.VerticalOffset
        Write-Host ("  scroll {0}: extent={1:0} viewport={2:0} scrollable={3:0} reached={4:0}" -f $BaseName, $extH, $vpH, $maxScroll, $reached)
        $ScrollViewer.ScrollToVerticalOffset(0)
        $Root.UpdateLayout()
    } else {
        Save-VisualToPng $Root $W $H $Scale $outMain
    }
}

function Save-ComboPopupSnapshot($Root, [double]$Scale, [string]$OutPath) {
    $sampleItem = $null
    if ($script:F1Model -and $script:F1Model.ItemsById) {
        foreach ($pref in @('upscaler_mode', 'dlss_preset', 'resolution', 'frame_generation')) {
            if ($script:F1Model.ItemsById.ContainsKey($pref)) { $sampleItem = $script:F1Model.ItemsById[$pref]; break }
        }
        if (-not $sampleItem -and $script:F1Model.AllItems.Count -gt 0) {
            $sampleItem = $script:F1Model.AllItems | Where-Object { $_.Kind -ne 'toggle' } | Select-Object -First 1
        }
    }
    if (-not $sampleItem) { return }

    # Build an off-screen preview using the exact F1Combo and F1ComboItem styles without opening any Win32 Popup HWND.
    $stage = New-Object Windows.Controls.Border
    $stage.Background = $Brush.dark
    $stage.Padding = New-Object Windows.Thickness(24)
    $stage.Resources = $Root.Resources

    $stack = New-Object Windows.Controls.StackPanel
    $hdr = New-Object Windows.Controls.TextBlock
    $hdr.Text = "$($sampleItem.Label) (opened dropdown popup)"
    $hdr.FontWeight = 'SemiBold'
    $hdr.FontSize = 14
    $hdr.Foreground = $Brush.text
    $hdr.Margin = New-Object Windows.Thickness(0, 0, 0, 10)
    [void]$stack.Children.Add($hdr)

    $cb = New-Object Windows.Controls.ComboBox
    $cb.Style = $Root.FindResource('F1Combo')
    $cb.Width = 260
    $cb.HorizontalAlignment = 'Left'
    $selIdx = 0
    for ($i = 0; $i -lt $sampleItem.Choices.Count; $i++) {
        $ch = $sampleItem.Choices[$i]
        $itemObj = New-Object Windows.Controls.ComboBoxItem
        $itemObj.Content = [string]$ch.Label
        $itemObj.Tag = $ch
        [void]$cb.Items.Add($itemObj)
        if ($ch.Id -ieq $sampleItem.CurrentId) { $selIdx = $i }
    }
    $cb.SelectedIndex = $selIdx
    [void]$stack.Children.Add($cb)

    $popupBorder = New-Object Windows.Controls.Border
    $popupBorder.Width = 260
    $popupBorder.HorizontalAlignment = 'Left'
    $popupBorder.MaxHeight = 320
    $popupBorder.Background = New-Brush '#131720'
    $popupBorder.BorderBrush = New-Brush '#364056'
    $popupBorder.BorderThickness = New-Object Windows.Thickness(1)
    $popupBorder.CornerRadius = New-Object Windows.CornerRadius(8)
    $popupBorder.Padding = New-Object Windows.Thickness(4)
    $popupBorder.Margin = New-Object Windows.Thickness(0, 4, 0, 0)

    $itemList = New-Object Windows.Controls.StackPanel
    $itemStyle = $Root.FindResource('F1ComboItem')
    for ($i = 0; $i -lt $sampleItem.Choices.Count; $i++) {
        $cbi = New-Object Windows.Controls.ComboBoxItem
        $cbi.Style = $itemStyle
        $cbi.Content = $sampleItem.Choices[$i].Label
        if ($i -eq $selIdx) { $cbi.IsSelected = $true }
        [void]$itemList.Children.Add($cbi)
    }
    $popupBorder.Child = $itemList
    [void]$stack.Children.Add($popupBorder)
    $stage.Child = $stack

    $stage.Measure((New-Object Windows.Size(340, 600)))
    $desW = [Math]::Max(340.0, [Math]::Ceiling($stage.DesiredSize.Width))
    $desH = [Math]::Max(180.0, [Math]::Ceiling($stage.DesiredSize.Height))
    Save-VisualToPng $stage $desW $desH $Scale $OutPath
}

function Invoke-Snapshot {
    $script:ReadOnlyMode = $true
    New-Item -ItemType Directory -Force -Path $Snapshot | Out-Null
    $outDir = (Resolve-Path -LiteralPath $Snapshot).Path
    $w = [double][Math]::Max(400, $SnapshotWidth)
    $h = [double][Math]::Max(300, $SnapshotHeight)
    $scale = [double][Math]::Max(0.5, [Math]::Min(4.0, $SnapshotScale))

    Write-Host ("snapshot mode: dir={0} size={1}x{2} scale={3:0.##} lang={4} settings={5}" -f $outDir, [int]$w, [int]$h, $scale, $(if ($SnapshotLang) { $SnapshotLang } else { '(from file/system)' }), $(if ($script:SettingsFileOverride) { $script:SettingsFileOverride } else { '(read-only repo)' }))

    # Initialize data exactly as a normal start would, without ever showing a window or writing any file.
    $ini = Read-LauncherIni $script:SettingsDir
    $script:ModeSaved = Test-SavedModeChoice $ini
    Select-Mode $(if ($script:ModeSaved) { $ini['mode'] } else { '3' })
    Select-RenderScale ([string]$ini[$RenderScaleIniKey])
    Select-FlipCover ([string]$ini[$FlipCoverIniKey])
    Sync-PrebuildPrefCombo
    Sync-CloseWhilePlayingChk
    Update-LastRunBanner
    Update-SettingsUi
    Update-SavesUi
    Update-ModsUi

    # Load F1 settings schema synchronously from the real victory.exe (or -SchemaFixture if explicitly supplied).
    $exe = Resolve-VictoryBinary
    $script:F1SchemaTriedExe = $exe
    if ($SchemaFixture -and (Test-Path -LiteralPath $SchemaFixture -PathType Leaf)) {
        $script:F1Schema = ConvertFrom-F1SchemaJson ([IO.File]::ReadAllText($SchemaFixture, [Text.Encoding]::UTF8))
    } else {
        $res = Get-F1SettingsSchema $exe $repo
        if ($res.Ok) {
            $script:F1Schema = $res.Schema
        } else {
            Show-F1Unavailable $res.Error
        }
    }

    # Populate This PC & Shader Cache in background (hidden processes only) as normal start does.
    Start-Readings
    [void](Wait-Background 60)

    if ($script:F1Schema) {
        $entries = Read-SettingsFile (Get-SettingsPath)
        Build-F1SettingsUi $entries
        $script:SetStamp = ''
        Update-SettingsUi
    }

    # Detach root visual from Window so no Win32 window is ever created or shown on screen.
    $root = $window.Content
    $window.Content = $null

    try {
        # 1. Play tab (viewport + optional update banner preview)
        $ui.NavPlay.IsChecked = $true
        Show-Page 'Play'
        Update-Layout ($w - 220 - 2)
        Save-VisualToPng $root $w $h $scale (Join-Path $outDir 'tab-play.png')

        if ($SnapshotUpdateBanner) {
            $verClean = $SnapshotUpdateBanner.Trim().TrimStart('v', 'V')
            $mockUpd = @{ HasUpdate = $true; HasAssets = $true; RemoteVersion = $verClean; BannerText = "Xiaohu v$verClean is out"; NotesUrl = $UpdateReleasesPageUrl; ZipSize = [int64]38692454 }
            Show-UpdateBanner -Kind 'available' -Title "Xiaohu v$verClean is out" -Sub 'Signed release package ready (36.9 MB). Updates program files in place and keeps your settings, saves, mods, and caches.' -UpdateInfo $mockUpd
            Save-VisualToPng $root $w $h $scale (Join-Path $outDir 'tab-play-update.png')
            Hide-UpdateBanner
        }

        # 1b. Prebuild Choice dialog overlay & Progress overlay (off-screen, over Play tab)
        $sampleStatus = @{
            PrebuildScope = 'none'; DriverChanged = $false; V3Listed = 1
            ListedTotal = 83604; WarmCount = 0; CommonTarget = 6545
            CacheFreeMB = [int64]240000; DriverCacheFreeMB = [int64]20000; CacheDir = ''
        }
        $sampleDec = Resolve-PrebuildDecision $sampleStatus 'ask'
        Show-PrebuildChoiceDialog $sampleDec $sampleStatus
        Save-VisualToPng $root $w $h $scale (Join-Path $outDir 'dialog-prebuild-choice.png')

        $ui.PrebuildChoicePanel.Visibility = 'Collapsed'
        $ui.PrebuildProgressPanel.Visibility = 'Visible'
        $ui.PbProgTitle.Text = 'Building all shaders...'
        $ui.PbProgBar.Value = 34.8
        $ui.PbProgCount.Text = '29,094 / 83,604 (34.8%)'
        $ui.PbProgRate.Text = '214.6 /s'
        $ui.PbProgEta.Text = 'about 4 minutes left'
        $ui.PbProgDetail.Text = 'Cached: 4,210 | Built: 24,884 | Elapsed: 136s'
        $ui.PbProgWarnBox.Visibility = 'Collapsed'
        $ui.PbProgCancelBtn.Content = 'Cancel (keep progress)'
        $ui.PbProgCancelBtn.IsEnabled = $true
        Save-VisualToPng $root $w $h $scale (Join-Path $outDir 'dialog-prebuild-progress.png')
        Hide-PrebuildOverlay

        # 1c. This PC secondary page
        $ui.NavSystem.IsChecked = $true
        Show-Page 'System'
        Update-Layout ($w - 220 - 2)
        Save-ScrollableSnapshot $root $ui.PageSystem $w $h $scale $outDir 'tab-system'

        # 2. Saves tab
        $ui.NavSaves.IsChecked = $true
        Show-Page 'Saves'
        Update-Layout ($w - 220 - 2)
        Save-ScrollableSnapshot $root $ui.PageSaves $w $h $scale $outDir 'tab-saves'

        # 3. Mods tab
        $ui.NavMods.IsChecked = $true
        Show-Page 'Mods'
        Update-Layout ($w - 220 - 2)
        Save-ScrollableSnapshot $root $ui.PageMods $w $h $scale $outDir 'tab-mods'

        # Controller tab
        $ui.NavController.IsChecked = $true
        Show-Page 'Controller'
        Update-Layout ($w - 220 - 2)
        Save-ScrollableSnapshot $root $ui.PageController $w $h $scale $outDir 'tab-controller'

        # 4. Report tab
        $ui.NavReport.IsChecked = $true
        Show-Page 'Report'
        Update-Layout ($w - 220 - 2)
        Save-VisualToPng $root $w $h $scale (Join-Path $outDir 'tab-report.png')

        # 5. Help tab
        $ui.NavHelp.IsChecked = $true
        Show-Page 'Help'
        Update-Layout ($w - 220 - 2)
        Save-ScrollableSnapshot $root $ui.PageHelp $w $h $scale $outDir 'tab-help'

        # 6. Settings tab: every F1 page (xiaohu, picture, untested) + expanded Advanced + opened dropdown popup
        $ui.NavSettings.IsChecked = $true
        Show-Page 'Settings'
        Update-Layout ($w - 220 - 2)
        if ($script:F1Model) {
            foreach ($p in @($script:F1Model.Pages | Where-Object { $_.Id -ne 'controller' })) {
                foreach ($rb in @($ui.F1TabBar.Children)) {
                    if ([string]$rb.Tag -eq $p.Id) {
                        $script:F1Syncing = $true
                        $rb.IsChecked = $true
                        $script:F1Syncing = $false
                    }
                }
                Show-F1SubPage $p.Id
                $ui.AdvancedExpander.IsExpanded = $false
                Save-ScrollableSnapshot $root $ui.PageSettings $w $h $scale $outDir ("settings-" + $p.Id)
            }

            # Settings -> Xiaohu with Advanced raw editor expanded
            foreach ($rb in @($ui.F1TabBar.Children)) {
                if ([string]$rb.Tag -eq 'xiaohu') {
                    $script:F1Syncing = $true
                    $rb.IsChecked = $true
                    $script:F1Syncing = $false
                }
            }
            Show-F1SubPage 'xiaohu'
            $ui.AdvancedExpander.IsExpanded = $true
            Save-ScrollableSnapshot $root $ui.PageSettings $w $h $scale $outDir 'settings-advanced'
            $ui.AdvancedExpander.IsExpanded = $false

            # Opened dropdown popup content rendered separately off-screen
            Save-ComboPopupSnapshot $root $scale (Join-Path $outDir 'settings-dropdown-popup.png')
        } else {
            Save-VisualToPng $root $w $h $scale (Join-Path $outDir 'settings-unavailable.png')
        }
    } finally {
        foreach ($j in @($script:Jobs)) { try { $j.Ps.Stop(); $j.Ps.Dispose(); $j.Rs.Dispose() } catch { } }
    }
    Write-Host 'snapshot: ok'
    exit 0
}

if ($Snapshot) { Invoke-Snapshot }
if ($SelfTest) { Invoke-SelfTest }

$ErrorActionPreference = 'Continue'
# Something unexpected in a button: said in the status bar, the window stays.
$window.Dispatcher.Add_UnhandledException({ param($s, $e) $e.Handled = $true; Set-Status (Get-SaveFailureText $e 'Something went wrong: ') })
$window.Add_ContentRendered({ Update-Layout; [void]$ui.PlayBtn.Focus() })
if ($CloseAfter -gt 0) {
    $window.WindowStartupLocation = 'Manual'; $window.Left = -30000; $window.Top = -30000
    $window.ShowActivated = $false; $window.ShowInTaskbar = $false
    $closer = New-Object Windows.Threading.DispatcherTimer
    $closer.Interval = [TimeSpan]::FromSeconds($CloseAfter)
    $closer.Add_Tick({ $closer.Stop(); $window.Close() })
    $closer.Start()
}
Initialize-Window
try { [void]$window.ShowDialog() }
catch { Show-Fatal "The launcher window stopped: $($_.Exception.Message)`r`nPLAY_FRAMEGEN.cmd still works." }
foreach ($j in @($script:Jobs)) { try { $j.Ps.Stop(); $j.Ps.Dispose(); $j.Rs.Dispose() } catch { } }
if ($CloseAfter -gt 0) {
    Write-Host "status: $($ui.StatusText.Text)"
    foreach ($r in $SysRows) { Write-Host ("{0,-24} {1}" -f $r.Label, $ui["Val$($r.Id)"].Text) }
    Write-Host "mode: $($script:Mode); recommended: $($script:Recommended); version: $($ui.VersionText.Text)"
    if (-not $script:Readings) { exit 1 }
}
exit 0
