# Benchmark of settings: one run of Native per configuration of a manifest, then the numbers of each run side by side.
#   pwsh -NoProfile -File scripts\bench-settings.ps1 -Config scripts\bench-settings.example.json [-Scene <name>] [-DryRun]
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\bench-settings.ps1 -Config ... [-Scene ...] [-DryRun]
# ASCII only; Windows PowerShell 5.1 and PowerShell 7. Dot-sourced by scripts\tests\bench-settings.ps1.
#
# The manifest is a JSON list of { "name", "env", "ini" }:
#   env:  { "XIAOHU_NATIVE_...": "value" } and any other variable Native is to get for that run
#   ini:  [ { "file": "...", "key": "...", "value": "..." } ]: one row of a settings file (Native's own is
#         7952987A/settings.ini, its [picture] and [untested] keys). file is an .ini inside Native's data folder
#         (%LOCALAPPDATA%\victory\data-native), named from there; a full path or one that leaves the folder is refused.
#         A key that is not in the file is added at its end.
#
# For each configuration:
#   - every file it touches is read as exact bytes and its hash kept, and a copy is laid beside it (<file>.before-bench);
#     the rows are written; afterwards the bytes go back whatever happened, the copy goes away, and it says so if a file
#     did not come back as it was. A bench that was cut short (the PC went off) finds the copy at its next start and puts
#     it back first;
#   - Native is started as the launcher starts it (target\native\xiaohu-native.exe run "<game exe>" --execute) with the bench
#     scene (XIAOHU_TEST_SCENE, default city-day,seat=foot,for=150) and an input script that presses A while the menu shows;
#   - the run is waited for: "test drive: END" in the newest log of Native's logs folder, or the game's own end. Only programs
#     started by this run are ever ended (the game's process is refused before the first configuration, not killed);
#   - the newest log is read from "test scene: READY" on: every 5-second line of render::frames and of host gives fps, ms a
#     frame and draws/frame; of those windows it takes the mean fps, the median / p95 / p99 of ms a frame (nearest rank), the
#     mean draws/frame, the highest card memory in use and how many lines say "hitch: frame ... took ... ms".
#   - one row per configuration goes to bench-results\<UTC>\results.csv, and the whole table to the console. A row is "ok"
#     only when its run reached "test scene: READY" and ended; one left in the menu is "no scene".
#
# The start is a short form of the launcher's: nothing of the launcher's Settings page goes along, and no folder of FSR or
# XeSS. So compare the rows of one table with each other, not with a game started from the launcher.
#
# -DryRun prints what each configuration would change and launch, and writes nothing.
param(
    [string]$Config = '',
    [string]$Scene = 'city-day,seat=foot,for=150',
    [switch]$DryRun,
    [string]$GameDir = '',
    [string]$NativeDataDir = '',
    [int]$TimeoutSeconds = 900
)

$script:BenchNativeExe = 'target\native\xiaohu-native.exe'
$script:BenchGameExe = 'game_scarlett_master.exe'
$script:BenchTitle = '7952987A'
$script:BenchInv = [Globalization.CultureInfo]::InvariantCulture
# What the copy of a settings file is called while a run has the file changed.
$script:BenchKeep = '.before-bench'

# The manifest as a list of @{ Name; Env (hashtable); Ini (@{ File; Key; Value }[]) }. Throws where it is not that shape.
function Read-BenchManifest([string]$Path) {
    if (-not [IO.File]::Exists($Path)) { throw "no such manifest: $Path" }
    # (-InputObject: Windows PowerShell 5.1 would hand a piped array over as one object)
    $parsed = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($Path))
    $list = if ($parsed -is [System.Array]) { $parsed } else { @($parsed) }
    $out = New-Object System.Collections.ArrayList
    foreach ($c in $list) {
        $name = "$($c.name)".Trim()
        if (-not $name) { throw "a configuration in $Path has no name" }
        $vars = @{}
        if ($c.PSObject.Properties['env'] -and $c.env) { foreach ($p in $c.env.PSObject.Properties) { $vars[$p.Name] = "$($p.Value)" } }
        $ini = New-Object System.Collections.ArrayList
        if ($c.PSObject.Properties['ini']) {
            foreach ($r in @($c.ini)) {
                if ($null -eq $r) { continue }
                $file = "$($r.file)".Trim(); $key = "$($r.key)".Trim()
                if (-not $file -or -not $key) { throw "configuration '$name' has an ini row without a file or a key" }
                [void]$ini.Add(@{ File = $file; Key = $key; Value = "$($r.value)" })
            }
        }
        [void]$out.Add(@{ Name = $name; Env = $vars; Ini = @($ini.ToArray()) })
    }
    Write-Output -NoEnumerate $out.ToArray()
}

# $Text with the row $Key set to $Value: the first such row (its indentation kept), the rest of the file as it was. No such
# row: one is added at the end.
function Set-IniLines([string]$Text, [string]$Key, [string]$Value) {
    $re = [regex]('(?m)^([ \t]*)' + [regex]::Escape($Key) + '[ \t]*=[^\r\n]*')
    $row = $Key + ' = ' + $Value
    if ($re.IsMatch($Text)) {
        return $re.Replace($Text, [System.Text.RegularExpressions.MatchEvaluator] { param($m) $m.Groups[1].Value + $row }, 1)
    }
    $nl = if ($Text.Contains("`r`n")) { "`r`n" } else { "`n" }
    if ($Text.Length -and -not $Text.EndsWith("`n")) { $Text += $nl }
    return $Text + $row + $nl
}

# The settings file a row names: always an .ini inside Native's data folder. This script writes into the file, so a manifest
# (which may come from somebody else) is not to reach any other file of the PC: a full path, a path that leaves the folder
# and a file that is no .ini are refused.
function Resolve-BenchFile([string]$File, [string]$NativeData) {
    if ([IO.Path]::IsPathRooted($File)) { throw "the settings file '$File' is a full path: name it from Native's data folder on, as in 7952987A/settings.ini" }
    $root = [IO.Path]::GetFullPath($NativeData).TrimEnd('\') + '\'
    $full = [IO.Path]::GetFullPath((Join-Path $root $File))
    if (-not $full.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) { throw "the settings file '$File' is outside Native's data folder" }
    if ([IO.Path]::GetExtension($full) -ine '.ini') { throw "the settings file '$File' is no .ini file" }
    return $full
}

# A bench that was cut short left the player's own file beside the changed one: it is put back. True where there was one.
function Restore-BenchLeft([string]$Path) {
    $keep = $Path + $script:BenchKeep
    if (-not [IO.File]::Exists($keep)) { return $false }
    [IO.File]::WriteAllBytes($Path, [IO.File]::ReadAllBytes($keep))
    [IO.File]::Delete($keep)
    return $true
}

# (The game and Native write the log and the settings while they run: read them without stopping them.)
function Read-BenchShared([string]$Path) {
    $fs = New-Object IO.FileStream($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
    try {
        $sr = New-Object IO.StreamReader($fs, [Text.Encoding]::UTF8)
        try { return $sr.ReadToEnd() } finally { $sr.Dispose() }
    } finally { $fs.Dispose() }
}

function Get-BenchSha([byte[]]$Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($sha.ComputeHash($Bytes)) -replace '-', '') } finally { $sha.Dispose() }
}

# Median of $Values (already sorted), averaging the two middle ones.
function Get-BenchMedian([double[]]$Values) {
    if (-not $Values.Count) { return $null }
    $n = $Values.Count
    if ($n % 2) { return $Values[($n - 1) / 2] }
    return ($Values[$n / 2 - 1] + $Values[$n / 2]) / 2
}

# Nearest rank: the smallest of the sorted $Values with at least $P of them at or below it.
function Get-BenchPercentile([double[]]$Values, [double]$P) {
    if (-not $Values.Count) { return $null }
    $i = [int][Math]::Ceiling($P * $Values.Count) - 1
    if ($i -lt 0) { $i = 0 }
    return $Values[$i]
}

# What the 5-second windows of a Native log say, from "test scene: READY" (or "test drive: START") on, up to the end of the
# drive. Without such a line every window of the log counts. Windows of render::frames give fps and ms a frame; where a log has
# none of them, those of host. Draws/frame, card memory and hitches come from their own lines.
function Measure-BenchLog([string]$Text) {
    $o = [ordered]@{ Windows = 0; FpsMean = $null; MsMedian = $null; MsP95 = $null; MsP99 = $null; DrawsMean = $null; VramPeakMB = 0; Hitches = 0; Ready = $false; Ended = $false }
    $lines = @("$Text" -split "`r?`n")
    $marker = $false
    foreach ($l in $lines) { if ($l -match 'test scene: READY|test drive: START') { $marker = $true; break } }
    $counting = -not $marker
    $fps = New-Object 'System.Collections.Generic.List[double]'
    $ms = New-Object 'System.Collections.Generic.List[double]'
    $hfps = New-Object 'System.Collections.Generic.List[double]'
    $hms = New-Object 'System.Collections.Generic.List[double]'
    $draws = New-Object 'System.Collections.Generic.List[double]'
    $peak = 0
    foreach ($l in $lines) {
        if ($l -match 'test scene: READY|test drive: START') { $counting = $true; $o.Ready = $true; continue }
        if ($l -match 'test drive: END') { $o.Ended = $true; break }
        if (-not $counting) { continue }
        if ($l -match 'render::frames: (\d+(?:\.\d+)?) fps, (\d+(?:\.\d+)?) ms a frame') {
            $fps.Add([double]$Matches[1]); $ms.Add([double]$Matches[2])
            if ($l -match ' (\d+) of (\d+) MiB on the card') { $v = [int]$Matches[1]; if ($v -gt $peak) { $peak = $v } }
        }
        if ($l -match 'host: (\d+(?:\.\d+)?) fps, (\d+(?:\.\d+)?) ms/frame') {
            $hfps.Add([double]$Matches[1]); $hms.Add([double]$Matches[2])
            if ($l -match '(\d+) draws/frame') { $draws.Add([double]$Matches[1]) }
        }
        if ($l -match 'card memory: .*in use (\d+) (?:MB|MiB) of a budget of') { $v = [int]$Matches[1]; if ($v -gt $peak) { $peak = $v } }
        if ($l -match 'hitch: frame \d+ took [\d.]+ ms') { $o.Hitches++ }
    }
    if (-not $ms.Count -and $hms.Count) { $ms = $hms; $fps = $hfps }
    $o.Windows = $ms.Count
    $o.VramPeakMB = $peak
    if ($ms.Count) {
        $o.FpsMean = ($fps | Measure-Object -Average).Average
        $sorted = [double[]]@($ms | Sort-Object)
        $o.MsMedian = Get-BenchMedian $sorted
        $o.MsP95 = Get-BenchPercentile $sorted 0.95
        $o.MsP99 = Get-BenchPercentile $sorted 0.99
    }
    if ($draws.Count) { $o.DrawsMean = ($draws | Measure-Object -Average).Average }
    return [pscustomobject]$o
}

# What the status of a run says: only a run whose log shows the scene ("test scene: READY") and that ended is 'ok'. One left
# in the menu has the menu's numbers, which measure nothing of the scene.
function Get-BenchStatus($Measured, [bool]$Ended) {
    if (-not $Measured.Windows) { return 'no samples' }
    if (-not $Measured.Ready) { return 'no scene' }
    if ($Ended) { return 'ok' }
    return 'timeout'
}

# Starts Native as the launcher does, with the bench scene: of the switches of Classic it keeps none (XIAOHU_NATIVE_* goes on,
# for tests), and $Vars of the configuration goes last.
function New-BenchStart([string]$Exe, [string]$GameExe, [string]$Scene, [string]$NativeData, [string]$GameFolder, [string]$InputScript, [string]$Repo, [hashtable]$Vars) {
    $psi = New-Object Diagnostics.ProcessStartInfo($Exe, "run `"$GameExe`" --execute")
    $psi.WorkingDirectory = Split-Path -Parent $Exe
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    # (Not $home: that name is PowerShell's own and cannot be written.)
    $above = Split-Path -Parent $NativeData.TrimEnd('\')
    $of = $psi.EnvironmentVariables
    foreach ($k in @($of.Keys)) { if ($k -match '^(?:XIAOHU|VICTORY|GTA6)_' -and $k -notmatch '^XIAOHU_NATIVE_') { $of.Remove($k) } }
    $of['XIAOHU_NATIVE_DATA_DIR'] = $NativeData
    $of['XIAOHU_NATIVE_CACHE_DIR'] = Join-Path $above 'cache-native'
    $of['XIAOHU_NATIVE_HOME'] = $NativeData
    $of['XIAOHU_HOME'] = $above
    $of['XIAOHU_DATA_DIR'] = Join-Path $above 'data'
    $classicIni = Join-Path $above ("data\$($script:BenchTitle)\settings.ini")
    if ([IO.File]::Exists($classicIni)) { $of['XIAOHU_NATIVE_CLASSIC_INI'] = $classicIni }
    $lines = Join-Path $Repo 'victory-settings.txt'
    if (-not [IO.File]::Exists($lines) -and [IO.File]::Exists((Join-Path $above 'victory-settings.txt'))) { $lines = Join-Path $above 'victory-settings.txt' }
    if ([IO.File]::Exists($lines)) { $of['XIAOHU_NATIVE_CLASSIC_LINES'] = $lines }
    $of['XIAOHU_NATIVE_GAME_DIR'] = $GameFolder
    $dlss = Join-Path $Repo 'nvidia-sdk\Streamline\bin\x64'
    if ([IO.File]::Exists((Join-Path $dlss 'nvngx_dlss.dll'))) { $of['XIAOHU_NATIVE_DLSS_PATH'] = $dlss; $of['XIAOHU_NATIVE_STREAMLINE_DIR'] = $dlss }
    $of['XIAOHU_TEST_SCENE'] = $Scene
    $of['XIAOHU_NATIVE_INPUT_SCRIPT'] = $InputScript
    foreach ($k in @($Vars.Keys)) { $of[$k] = "$($Vars[$k])" }
    return $psi
}

# SPACE to the game's own window, once it has the foreground: the profile screen after a start asks for the keyboard, and the
# input script's pad presses do not pass it. (Only the game's window gets it, never the window that is in front.)
function Send-BenchSpace {
    if (-not ('XiaohuBench.Key' -as [type])) {
        Add-Type -Namespace XiaohuBench -Name Key -MemberDefinition @'
[DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
'@
    }
    $g = @(Get-Process -Name 'nxiaohu' -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne [IntPtr]::Zero }) | Select-Object -First 1
    if (-not $g) { return }
    $h = [IntPtr]$g.MainWindowHandle
    if ([XiaohuBench.Key]::GetForegroundWindow() -ne $h) {
        [void][XiaohuBench.Key]::SetForegroundWindow($h)
        Start-Sleep -Milliseconds 200
        if ([XiaohuBench.Key]::GetForegroundWindow() -ne $h) { return }
    }
    [XiaohuBench.Key]::keybd_event(0x20, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 120
    [XiaohuBench.Key]::keybd_event(0x20, 0, 2, [UIntPtr]::Zero)
}

# Ends the programs of a bench run that are still there: only those that began after $Since, so a game somebody else started
# is left alone.
function Stop-BenchRun([datetime]$Since) {
    foreach ($name in 'nxiaohu', 'game_scarlett_master', 'xiaohu-native') {
        foreach ($p in @(Get-Process -Name $name -ErrorAction SilentlyContinue)) {
            try { if ($p.StartTime -ge $Since) { $p.Kill() } } catch { }
        }
    }
}

# The logs of Native's logs folder made at or after $Since, oldest first. (A run that reloads the title goes on in a second
# file, "<name>-again2.log", so a run is read as all of them together and not as the newest alone. When they were made,
# not when they were last written: the log of the run before is not this run's, however close its last write is.)
function Get-BenchLogs([string]$LogsDir, [datetime]$Since) {
    $files = @(Get-ChildItem -LiteralPath $LogsDir -File -Filter 'native-*.log' -ErrorAction SilentlyContinue |
        Where-Object { $_.CreationTime -ge $Since } | Sort-Object LastWriteTime)
    Write-Output -NoEnumerate @($files | ForEach-Object { $_.FullName })
}

function Read-BenchLogs([string[]]$Paths) {
    $text = New-Object Text.StringBuilder
    foreach ($p in $Paths) { [void]$text.AppendLine((Read-BenchShared $p)) }
    return $text.ToString()
}

# Puts the bytes of every file of $Snapped back where the file is not as it was. Returns the paths that could not be put back.
function Restore-BenchFiles($Snapped) {
    $bad = New-Object System.Collections.ArrayList
    foreach ($s in $Snapped) {
        try {
            $now = $null
            if ([IO.File]::Exists($s.Path)) { $now = Get-BenchSha ([IO.File]::ReadAllBytes($s.Path)) }
            if ($now -cne $s.Sha) {
                [IO.File]::WriteAllBytes($s.Path, $s.Bytes)
                if ((Get-BenchSha ([IO.File]::ReadAllBytes($s.Path))) -cne $s.Sha) { [void]$bad.Add($s.Path); continue }
            }
            # The file is as it was: the copy beside it has done its work. (Where it is not, the copy stays.)
            $keep = $s.Path + $script:BenchKeep
            if ([IO.File]::Exists($keep)) { [IO.File]::Delete($keep) }
        } catch { [void]$bad.Add($s.Path) }
    }
    return @($bad.ToArray())
}

function Format-BenchNumber($Value, [string]$Format) {
    if ($null -eq $Value) { return '' }
    return ([double]$Value).ToString($Format, $script:BenchInv)
}

# ---- Main -------------------------------------------------------------------------------------------------------

if ($MyInvocation.InvocationName -eq '.') { return }
if (-not $Config) {
    Write-Host 'Usage: scripts\bench-settings.ps1 -Config <manifest.json> [-Scene <name>] [-DryRun] [-GameDir <folder>] [-NativeDataDir <folder>] [-TimeoutSeconds <n>]'
    exit 2
}
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$exe = Join-Path $repo $script:BenchNativeExe
if (-not $NativeDataDir) { $NativeDataDir = Join-Path $env:LOCALAPPDATA 'victory\data-native' }
$NativeDataDir = [IO.Path]::GetFullPath($NativeDataDir)
$logsDir = Join-Path $NativeDataDir 'logs'
$configs = Read-BenchManifest $Config
if (-not $configs.Count) { throw "no configurations in $Config" }
# The game's folder: -GameDir, else game_dir.txt of this folder (as play-gta6-framegen.ps1 writes it).
if (-not $GameDir) {
    $gd = Join-Path $repo 'game_dir.txt'
    if ([IO.File]::Exists($gd)) { $GameDir = @([IO.File]::ReadAllLines($gd) | Where-Object { $_.Trim() } | ForEach-Object { $_.Trim() } | Select-Object -First 1)[0] }
}
$gameExe = if ($GameDir) { Join-Path $GameDir $script:BenchGameExe } else { '' }
$utc = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHHmmssZ', $script:BenchInv)
$outDir = Join-Path $repo "bench-results\$utc"

if ($DryRun) {
    $gameShown = if ($gameExe) { $gameExe } else { '<game folder: -GameDir or game_dir.txt>' }
    Write-Host "dry run: $($configs.Count) configuration(s) of $Config; scene $Scene"
    Write-Host "  native: $(if ([IO.File]::Exists($exe)) { $exe } else { "$exe (not built)" })"
    Write-Host "  game:   $(if ($gameExe -and [IO.File]::Exists($gameExe)) { $gameExe } else { "$gameShown (not found)" })"
    Write-Host "  data:   $NativeDataDir"
    $n = 0
    foreach ($c in $configs) {
        $n++
        Write-Host ''
        Write-Host "[$n] $($c.Name)"
        if ($c.Ini.Count) { foreach ($r in $c.Ini) { Write-Host ("  ini  {0}: {1} = {2}" -f (Resolve-BenchFile $r.File $NativeDataDir), $r.Key, $r.Value) } }
        else { Write-Host '  ini  (none)' }
        if ($c.Env.Count) { foreach ($k in @($c.Env.Keys | Sort-Object)) { Write-Host ("  env  {0}={1}" -f $k, $c.Env[$k]) } }
        else { Write-Host '  env  (none)' }
        Write-Host ("  run  `"{0}`" run `"{1}`" --execute   (XIAOHU_TEST_SCENE={2})" -f $exe, $gameShown, $Scene)
    }
    Write-Host ''
    Write-Host "would write $outDir\results.csv"
    exit 0
}

if (-not [IO.File]::Exists($exe)) { throw "Native is not built here: $exe" }
if (-not $gameExe -or -not [IO.File]::Exists($gameExe)) { throw "no $($script:BenchGameExe): pass -GameDir, or write the game's folder in game_dir.txt" }
if (-not [IO.Directory]::Exists($logsDir)) { throw "no logs folder of Native: $logsDir (start Native once first)" }
if (@(Get-Process -Name 'nxiaohu', 'game_scarlett_master' -ErrorAction SilentlyContinue).Count) { throw 'the game is running: close it before the bench' }

# What a bench that was cut short left changed goes back before anything is measured.
foreach ($path in @($configs | ForEach-Object { $_.Ini } | Where-Object { $null -ne $_ } | ForEach-Object { Resolve-BenchFile $_.File $NativeDataDir } | Sort-Object -Unique)) {
    if (Restore-BenchLeft $path) { Write-Host "an earlier bench did not end: your own $path is put back" }
}

[void][IO.Directory]::CreateDirectory($outDir)
# The input script Native plays while the menu shows: A every two seconds, dropped once the world is drawn.
$inputScript = Join-Path $outDir 'input-menu.txt'
$menu = @(for ($s = 2; $s -lt 600; $s += 2) { "${s}s press A 200 menu" })
[IO.File]::WriteAllText($inputScript, (($menu -join "`r`n") + "`r`n"), (New-Object Text.UTF8Encoding($false)))

$rows = New-Object System.Collections.ArrayList
$n = 0
foreach ($c in $configs) {
    $n++
    Write-Host "[$n/$($configs.Count)] $($c.Name) ..." -NoNewline
    $row = [ordered]@{ config = $c.Name; fps_mean = ''; ms_median = ''; ms_p95 = ''; ms_p99 = ''; draws_mean = ''; vram_peak_mb = ''; hitches = ''; windows = 0; status = ''; log = '' }
    $snapped = New-Object System.Collections.ArrayList
    $status = ''
    try {
        # The files as they are, by their exact bytes.
        foreach ($r in $c.Ini) {
            $path = Resolve-BenchFile $r.File $NativeDataDir
            if (@($snapped | Where-Object { $_.Path -ieq $path }).Count) { continue }
            if (-not [IO.File]::Exists($path)) { throw "no such settings file: $path" }
            $bytes = [IO.File]::ReadAllBytes($path)
            # (The copy on the drive is for a run that never comes to its end: see Restore-BenchLeft.)
            [IO.File]::WriteAllBytes($path + $script:BenchKeep, $bytes)
            [void]$snapped.Add(@{ Path = $path; Bytes = $bytes; Sha = (Get-BenchSha $bytes) })
        }
        foreach ($r in $c.Ini) {
            $path = Resolve-BenchFile $r.File $NativeDataDir
            $text = [IO.File]::ReadAllText($path, [Text.Encoding]::UTF8)
            $new = Set-IniLines $text $r.Key $r.Value
            if ($new -cne $text) { [IO.File]::WriteAllText($path, $new, (New-Object Text.UTF8Encoding($false))) }
        }

        $started = Get-Date
        $p = [Diagnostics.Process]::Start((New-BenchStart $exe $gameExe $Scene $NativeDataDir $GameDir $inputScript $repo $c.Env))
        $so = $p.StandardOutput.ReadToEndAsync(); $se = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(180000)) { Stop-BenchRun $started }
        $code = if ($p.HasExited) { $p.ExitCode } else { -1 }
        $p.Dispose()
        $said = ''
        if ($so.Wait(2000)) { $said = "$($so.Result)" }
        if ($se.Wait(2000) -and $se.Result) { $said += "$($se.Result)" }
        if ($code -ne 0) {
            $status = 'starter failed'
            Write-Host " starter ended with $code"
            Write-Host ($said.Trim() -replace '(?m)^', '    ')
        }

        # Waited for: the end of the drive, or the game's end.
        $logs = @()
        $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
        $ended = $false; $ready = $false
        while ($status -ne 'starter failed' -and (Get-Date) -lt $deadline) {
            $logs = Get-BenchLogs $logsDir $started
            if ($logs.Count) {
                $seen = Read-BenchLogs $logs
                if ($seen -match 'test scene: READY|test drive: START') { $ready = $true }
                if ($seen -match 'test (?:drive|scene): END') { $ended = $true; break }
            }
            if ($logs.Count -and -not @(Get-Process -Name 'nxiaohu' -ErrorAction SilentlyContinue).Count) { $ended = $true; break }
            if (-not $ready) { Send-BenchSpace }
            Start-Sleep -Seconds 3
        }
        if ($status -ne 'starter failed') {
            Start-Sleep -Seconds 2
            Stop-BenchRun $started
            $logs = Get-BenchLogs $logsDir $started
        }

        if ($logs.Count) {
            $m = Measure-BenchLog (Read-BenchLogs $logs)
            $row.log = $logs[$logs.Count - 1]
            $row.fps_mean = Format-BenchNumber $m.FpsMean '0.0'
            $row.ms_median = Format-BenchNumber $m.MsMedian '0.0'
            $row.ms_p95 = Format-BenchNumber $m.MsP95 '0.0'
            $row.ms_p99 = Format-BenchNumber $m.MsP99 '0.0'
            $row.draws_mean = Format-BenchNumber $m.DrawsMean '0'
            $row.vram_peak_mb = "$($m.VramPeakMB)"
            $row.hitches = "$($m.Hitches)"
            $row.windows = $m.Windows
            if (-not $status) { $status = Get-BenchStatus $m $ended }
        } elseif (-not $status) {
            $status = 'no log'
        }
    } catch {
        $status = "error: $($_.Exception.GetBaseException().Message)"
    } finally {
        $bad = @(Restore-BenchFiles $snapped)
        if ($bad.Count) { $status = "$status; could not put back: $($bad -join ', ') (your own is beside it, as <name>$($script:BenchKeep))" }
    }
    $row.status = $status
    [void]$rows.Add($row)
    Write-Host " $status"
}

$table = @($rows | ForEach-Object { [pscustomobject]$_ })
$csv = Join-Path $outDir 'results.csv'
$table | Export-Csv -LiteralPath $csv -NoTypeInformation -Encoding UTF8
Write-Host ''
Write-Host (($table | Format-Table -AutoSize | Out-String).TrimEnd())
Write-Host "results: $csv"
$broken = @($rows | Where-Object { $_.status -notin 'ok' })
if ($broken.Count) { exit 1 }
