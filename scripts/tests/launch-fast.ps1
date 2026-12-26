# Test of the fast click (XIAOHU_LAUNCH_FAST, scripts\launch-checks.ps1): what a start may leave out, and that it never
# leaves out more. No game, no window, no driver touched.
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\launch-fast.ps1 [-Work <folder>]
# The real start scripts run whole in a copy under -Work (default: the TEMP folder) with a LOCALAPPDATA of its own; a small
# script stands in for victory.exe and notes when it is called and with what.
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
if (-not $Work) { $Work = $env:TEMP }
$root = Join-Path $Work ("launch-fast-test-{0}" -f $PID)
$utf8 = New-Object Text.UTF8Encoding($false)
$fails = 0
function Check([bool]$ok, [string]$what) { if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:fails++ } }
function Put([string]$Path, [string]$Text = 'x') { $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Path)); [IO.File]::WriteAllText($Path, $Text, $utf8) }
function Touch([string]$Path) { [IO.File]::SetLastWriteTimeUtc($Path, [IO.File]::GetLastWriteTimeUtc($Path).AddSeconds(5)) }

$before = @{}; Get-ChildItem Env: | ForEach-Object { $before[$_.Name] = $_.Value }
function Reset-Env {
    foreach ($v in @(Get-ChildItem Env:)) { if (-not $before.ContainsKey($v.Name) -or $v.Name -match '^(?:XIAOHU|VICTORY|GTA6)_') { Remove-Item -LiteralPath "Env:$($v.Name)" -ErrorAction SilentlyContinue } }
    foreach ($k in $before.Keys) { if ($k -notmatch '^(?:XIAOHU|VICTORY|GTA6)_') { [Environment]::SetEnvironmentVariable($k, $before[$k]) } }
}

$box = Join-Path $root 'release a'; $local = Join-Path $root 'local'; $game = Join-Path $root 'game'; $drs = Join-Path $root 'drs'
$exe = Join-Path $box 'target\release\victory.exe'; $file = Join-Path $box 'victory-settings.txt'
$store = 'blobs-windows-v1-' + ('9' * 64) + '-0020000000100863-plain'   # as victory.exe names it: by card and driver
$pipes = Join-Path $local 'victory\cache\pipelines'; $title = Join-Path $local 'victory\data\7952987A'; $ready = Join-Path $local 'victory\launch-ready.txt'
$backups = Join-Path $root 'backups'; $notes = Join-Path $root 'notes.txt'; $driverFile = Join-Path $root 'driver.txt'
try {
    Reset-Env
    foreach ($f in 'launch-checks.ps1', 'play-foxhound.ps1', 'play-gta6-framegen.ps1') { $null = [IO.Directory]::CreateDirectory((Join-Path $box 'scripts')); Copy-Item -LiteralPath (Join-Path $scripts $f) -Destination (Join-Path $box 'scripts') }
    Put $exe; Put (Join-Path $box 'VERSION') '3.8.0'; Put (Join-Path $box 'RELEASE\MANIFEST.txt'); Put (Join-Path $box 'scripts\cpu-check.ps1') 'exit 0'
    foreach ($f in 'D3D12\D3D12Core.dll', 'target\release\D3D12\D3D12Core.dll', 'nvidia-sdk\Streamline\bin\x64\nvngx_dlss.dll', 'nvidia-sdk\Streamline\bin\x64\sl.interposer.dll') { Put (Join-Path $box $f) }
    [IO.File]::WriteAllBytes((New-Item -ItemType File -Force (Join-Path $game 'game_scarlett_master.exe')).FullName, (New-Object byte[] (1MB + 64))); Put (Join-Path $game 'shaders.rpf')
    Put (Join-Path $drs 'nvdrsdb0.bin') 'profiles'; Put (Join-Path $drs 'nvdrsdb1.bin') 'profiles'; Put (Join-Path $drs 'nvdrssel.bin') '0'
    Put $driverFile 'card|610.74'
    # The stand-in for victory.exe: notes the call, and for a run which backups were there and what it was handed.
    Put (Join-Path $box 'victory.ps1') @'
$n = $env:TEST_NOTES
[IO.File]::AppendAllText($n, "$($args[0])`n")
if ($args[0] -eq 'run') {
    $s = @(Get-ChildItem -LiteralPath $env:TEST_BACKUPS -Directory -Filter '7952987A-*' -ErrorAction SilentlyContinue | Where-Object { $_.Name -notlike '*-incomplete' } | Sort-Object Name | Select-Object -Last 1)
    $whole = $false
    try { $whole = $s.Count -and [IO.File]::ReadAllText((Join-Path $s[0].FullName 'saves\slot\0')) -ceq [IO.File]::ReadAllText((Join-Path $env:TEST_TITLE 'saves\slot\0')) } catch { }
    [IO.File]::AppendAllText($n, "backups=$(@(Get-ChildItem -LiteralPath $env:TEST_BACKUPS -Directory -ErrorAction SilentlyContinue).Count) whole=$([bool]$whole)`n")
    $h = (Get-ChildItem Env: | Where-Object { $_.Name -match '^(?:XIAOHU|VICTORY|GTA6)_' -and $_.Name -notmatch 'LAUNCH_FAST$' } | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join "`n"
    [IO.File]::WriteAllText("$n.env", "$args`n$h")
}
exit 0
'@
    # Made up: the card, the driver, the PC. (Files, not variables: the readings are taken in another runspace too.)
    $stand = @'

$StandDir = '<ROOT>'
function Get-SelectedCard([string]$Named) { [IO.File]::AppendAllText("$StandDir\notes.txt", "card`n"); [pscustomobject]@{ Name = 'NVIDIA GeForce RTX 4070'; DedicatedMB = [int64]12282; DriverVersion = '32.0.16.1074'; HasMonitor = $true; ScreenOn = ''; IsIntegrated = $false } }
function Get-DisplayDriverId { [IO.File]::ReadAllText("$StandDir\driver.txt") }
function Get-LaunchReadings([string]$GameDir, [string]$CacheDir) { for ($i = 0; $i -lt 50; $i++) { try { [IO.File]::AppendAllText("$StandDir\readings.txt", "$([Threading.Thread]::CurrentThread.ManagedThreadId)`n"); break } catch { Start-Sleep -Milliseconds 5 } }; @{ RamMB = [int64]32600; CommitMB = [int64]90000; PageDrives = @(); DataDrive = ''; GameDrive = ''; FreeMB = @{}; Hags = 'on'; WindowsBuild = 26100; OnBattery = $false; PowerSaver = $false; Cold = $false } }
function Get-ScreenHz { 144 }
# Another program's victory.exe on this PC is nothing to this test: only the command line in running.txt runs here.
function Get-Process { if (("$($args | ForEach-Object { $_ })" -like '*victory*') -and (Test-Path -LiteralPath "$StandDir\running.txt")) { [pscustomobject]@{ Id = 4; Path = '' } } }
function Get-CimInstance { if ("$args" -like '*Win32_Process *') { if (Test-Path -LiteralPath "$StandDir\running.txt") { [pscustomobject]@{ ProcessId = 4; CommandLine = [IO.File]::ReadAllText("$StandDir\running.txt") } } } else { CimCmdlets\Get-CimInstance @args } }
function Get-NvidiaDriverAdvice { }
function Get-MissingRuntimeLine { '' }
function Get-OldRuntimeLine { '' }
function Initialize-FsrFiles { }
'@.Replace('<ROOT>', $root)
    $inStart = $stand + @'

function Resolve-XiaohuExe([string]$Repo, [string]$Build) { Join-Path $Repo 'victory.ps1' }
${function:Get-NvidiaProfileIdReal} = ${function:Get-NvidiaProfileId}
function Get-NvidiaProfileId { Get-NvidiaProfileIdReal "$StandDir\drs" }
function Get-NvidiaShaderHeapStatus([string]$VictoryExe, [string]$GpuName, [int64]$CardMB) { [IO.File]::AppendAllText("$StandDir\notes.txt", "nv-profile`n"); if (Test-Path "$StandDir\turn.txt") { [IO.Directory]::Delete("$env:LOCALAPPDATA\victory-run"); $null = New-Item -ItemType Junction -Path "$env:LOCALAPPDATA\victory-run" -Target "$StandDir\release b" }; $mb = [int][IO.File]::ReadAllText("$StandDir\heap.txt"); @{ Checked = $true; IsNvidia = $true; NeedsFix = $mb -lt 1024; HeapMB = $mb; TargetMB = 2048; CanAutoFix = $false; Detail = "heap $mb" } }
'@
    [IO.File]::AppendAllText((Join-Path $box 'scripts\launch-checks.ps1'), $inStart, $utf8)
    Put (Join-Path $root 'heap.txt') '2048'

    # One start, as the window makes it. Returns what was asked on the way, and what the game got.
    function Start-Once([string]$Fast, [string]$Repo = $box, [hashtable]$More = @{}) {
        foreach ($f in $notes, "$notes.env", (Join-Path $root 'readings.txt')) { [IO.File]::Delete($f) }
        Reset-Env
        $env:LOCALAPPDATA = $local; $env:TEMP = Join-Path $local 'Temp'; $env:TMP = $env:TEMP; $null = [IO.Directory]::CreateDirectory($env:TEMP)
        $env:TEST_NOTES = $notes; $env:TEST_BACKUPS = $backups; $env:TEST_TITLE = $title
        $env:XIAOHU_SAVE_BACKUPS = $backups; $env:XIAOHU_AUTO_PROFILE = '0'; $env:VICTORY_DRIVER_ADVICE_SHOWN = '1'
        $env:VICTORY_PREBUILD_HANDLED = '1'; $env:VICTORY_PREBUILD_MODE = 'common'; $env:VICTORY_PREBUILD_PIPELINES = $pipes
        if ($Fast) { $env:XIAOHU_LAUNCH_FAST = $Fast }
        foreach ($k in $More.Keys) { Set-Item "Env:$k" $More[$k] }
        $said = & (Join-Path $Repo 'scripts\play-gta6-framegen.ps1') -Mode 1 -GameDir $game *>&1 | Out-String
        $lines = @(if (Test-Path -LiteralPath $notes) { [IO.File]::ReadAllLines($notes) })
        @{
            Heap = @($lines -ceq 'nv-profile').Count; Cards = @($lines -ceq 'card').Count; Runs = @($lines -ceq 'run').Count
            Backup = "$(@($lines -like 'backups=*')[0])"; Said = $said
            Readings = @(if (Test-Path -LiteralPath (Join-Path $root 'readings.txt')) { [IO.File]::ReadAllLines((Join-Path $root 'readings.txt')) }).Count
            # (The start's own number and time stand in the names of a few files.)
            Got = $(if (Test-Path -LiteralPath "$notes.env") { [IO.File]::ReadAllText("$notes.env") -replace [regex]::Escape("$PID"), 'PID' -replace '\d{8}-\d{6}', 'TIME' } else { '' })
        }
    }
    $made = { param($r) @(Get-ChildItem -LiteralPath $backups -Directory -ErrorAction SilentlyContinue).Count }

    # ---- Whole starts ----
    # 1. The first click ever: no saves, no shaders, no stamp.
    $r = Start-Once '1'
    Check ($r.Runs -eq 1 -and $r.Heap -eq 1) 'first click ever: the game starts and the driver''s profile is asked'
    Check ($r.Said -like '*No saves yet*' -and (& $made) -eq 0) 'first click ever: no saves yet is said, no empty backup is made'
    Check (@([IO.File]::ReadAllLines($ready)).Count -eq 1) 'first click ever: the good answer leaves one stamp'
    Remove-Item -LiteralPath $ready

    foreach ($f in 'saves\slot\0', 'saves\slot\manifest', 'storage\settings\settings.xml', 'settings.ini') { Put (Join-Path $title $f) "content of $f" }
    Put (Join-Path $pipes 'created-pipelines.bin'); Put (Join-Path $pipes 'prebuild-state.txt') 'scope=used'; Put (Join-Path $pipes "$store\blobs-0.pak")
    # 2. Switched off: everything is asked at every start, and no stamp is written.
    $off = Start-Once ''
    Check ($off.Heap -eq 1 -and $off.Cards -eq 2 -and $off.Readings -eq 1 -and -not (Test-Path -LiteralPath $ready)) 'off: every start asks as it always did, and writes no stamp'
    # 3. Switched on: first with no stamp, then warm.
    $r = Start-Once '1'
    Check ($r.Heap -eq 1 -and $r.Got -ceq $off.Got) 'on, no stamp: asked; the game gets the same command line and variables as with the switch off'
    $n = & $made
    $r = Start-Once '1'
    Check ($r.Runs -eq 1 -and $r.Heap -eq 0 -and $r.Cards -eq 1 -and $r.Readings -eq 1) "warm click: the profile is not asked, card and PC are read once (heap $($r.Heap), card $($r.Cards), readings $($r.Readings))"
    Check ($r.Got -ceq $off.Got) 'warm click: the game gets the same command line and variables as with the switch off'
    Check ((& $made) -eq $n + 1 -and $r.Backup -ceq "backups=$($n + 1) whole=True") "warm click: the backup of the saves is made, and whole before the program is called ($($r.Backup))"
    # A save that another program holds: the start says that it was not backed up and goes on, with the switch as without.
    $held = [IO.File]::Open((Join-Path $title 'saves\slot\0'), [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    try { $a = Start-Once ''; Start-Sleep -Milliseconds 1100; $b = Start-Once '1' } finally { $held.Dispose() }
    Check ($a.Runs -eq 1 -and $a.Said -like '*Saves NOT backed up this time*' -and $b.Runs -eq 1 -and $b.Said -like '*Saves NOT backed up this time*' -and $b.Got -ceq $a.Got) 'a save held by another program: said, and started, with the switch as without'
    Check (@(Get-ChildItem -LiteralPath $backups -Directory | Where-Object { $_.Name -like '*-incomplete*' }).Count -eq 2 -and (Start-Once '1').Backup -like '*whole=True') 'the copies cut short are named so, and the next backup is whole again'
    # A short helper run of the window still at work does not stop the start; the game, a shader build, and a program whose
    # command line cannot be read (started as administrator) do, before anything is called or copied.
    foreach ($c in @('shader-key --probe-cache', 1), @('nv-profile', 1), @('run --execute "E:\g\game.exe"', 0), @('preload --used', 0), @('', 0)) {
        Put (Join-Path $root 'running.txt') $(if ($c[0]) { '"E:\x y\victory.exe" ' + $c[0] } else { '' })
        $n = & $made; $r = Start-Once ''
        Check ($r.Runs -eq $c[1] -and ($r.Said -like '*already running*') -eq ($c[1] -eq 0) -and (& $made) -eq $n + $c[1]) "victory.exe '$($c[0])' is running: $(if ($c[1]) { 'the game starts, saves backed up' } else { 'the start is stopped' })"
    }
    [IO.File]::Delete((Join-Path $root 'running.txt'))
    # 4. By a line of victory-settings.txt, by its old name; and off there against on in the window.
    Put $file 'VICTORY_LAUNCH_FAST=on'; $null = Start-Once ''; $r = Start-Once ''
    Check ($r.Heap -eq 0) 'the switch counts in victory-settings.txt'
    Put $file 'XIAOHU_LAUNCH_FAST=0'; $r = Start-Once '1'
    Check ($r.Heap -eq 1 -and $r.Cards -eq 2) 'XIAOHU_LAUNCH_FAST=0 in the file wins over the window'
    [IO.File]::Delete($file)
    # 5. After an update: another version, or the same version with another program.
    $null = Start-Once '1'
    Put (Join-Path $box 'VERSION') '3.8.1'
    $r = Start-Once '1'; $w = Start-Once '1'
    Check ($r.Heap -eq 1 -and $w.Heap -eq 0) 'after an update: asked once, then no more'
    Touch (Join-Path $box 'victory.ps1')
    Check ((Start-Once '1').Heap -eq 1) 'after a changed program under the same version: asked'
    # 6. After a driver update; after the same driver was put in again (its profiles are written anew).
    Put $driverFile 'card|612.10'
    $r = Start-Once '1'; $w = Start-Once '1'
    Check ($r.Heap -eq 1 -and $w.Heap -eq 0) 'after a driver update: asked once, then no more'
    Touch (Join-Path $drs 'nvdrsdb0.bin')
    Check ((Start-Once '1').Heap -eq 1) 'after the driver''s profiles were written: asked'
    # 7. The stamp damaged: empty, cut off, other bytes, too large, a folder in its place.
    $null = Start-Once '1'; $good = [IO.File]::ReadAllText($ready)
    foreach ($c in @('empty', ''), @('cut off', $good.TrimEnd().Substring(0, $good.TrimEnd().Length - 1)), @('one sign changed', ($good -replace '=(.)', { "=$(if ($_.Groups[1].Value -eq '0') { '1' } else { '0' })" })), @('other bytes', "`0`0`0nv-heap`0"), @('too large', ('x' * 70KB))) {
        if ($PSVersionTable.PSVersion.Major -lt 6 -and $c[0] -eq 'one sign changed') { $c[1] = [regex]::Replace($good, '=(.)', { param($m) "=$(if ($m.Groups[1].Value -eq '0') { '1' } else { '0' })" }) }
        Put $ready $c[1]
        $r = Start-Once '1'; $w = Start-Once '1'
        Check ($r.Runs -eq 1 -and $r.Heap -eq 1 -and $w.Heap -eq 0) "stamp damaged ($($c[0])): asked, then mended"
    }
    [IO.File]::Delete($ready); $null = [IO.Directory]::CreateDirectory($ready)
    $r = Start-Once '1'
    Check ($r.Runs -eq 1 -and $r.Heap -eq 1) 'a folder in the stamp''s place: asked, and the game starts'
    [IO.Directory]::Delete($ready)
    # 8. A heap that is too small is no good answer: asked, and said, at every start.
    Put (Join-Path $root 'heap.txt') '512'
    $r = Start-Once '1'; $w = Start-Once '1'
    Check ($r.Heap -eq 1 -and $w.Heap -eq 1 -and $w.Said -like '*heap 512*' -and -not (Test-Path -LiteralPath $ready)) 'a shader heap that is too small is asked and said at every start'
    Put (Join-Path $root 'heap.txt') '2048'
    # 9. Both switches by their defaults, as a release that turns them on has them; the player's 0 still turns them off.
    $lc = Join-Path $box 'scripts\launch-checks.ps1'; $lcWas = [IO.File]::ReadAllText($lc)
    Put $lc ($lcWas.Replace('$script:LaunchFastDefault = ''0''', '$script:LaunchFastDefault = ''1''').Replace('$script:StablePathDefault = ''0''', '$script:StablePathDefault = ''auto'''))
    $link = Join-Path $local 'victory-run'
    $linkSaid = $link.Replace("$PID", 'PID'); $boxSaid = $box.Replace("$PID", 'PID')   # as Got has them
    $null = Start-Once ''; $r = Start-Once ''
    Check ($r.Heap -eq 0 -and $r.Got -clike "*VICTORY_MENU_FILE=$linkSaid\victory-settings.txt*") 'on by default: a warm click asks nothing, and a new folder starts through the fixed launch path'
    Check ($r.Got.Replace("$linkSaid\", "$boxSaid\") -ceq (Start-Once '0' $box @{ XIAOHU_STABLE_PATH = '0' }).Got.Replace("`nXIAOHU_STABLE_PATH=0", '')) 'on by default: but for that path the game gets what it got; 0 turns both off'
    # The link turned by an older version's start, which knows nothing of who has it, just before the game: this folder's
    # own program starts all the same.
    $null = [IO.Directory]::CreateDirectory((Join-Path $root 'release b\scripts')); [IO.File]::Delete($ready); Put (Join-Path $root 'turn.txt')
    $r = Start-Once ''
    Check ($r.Runs -eq 1 -and $r.Said -like '*turned to another folder*' -and $r.Got -clike "*VICTORY_MENU_FILE=$boxSaid\victory-settings.txt*" -and $r.Got -notlike "*$linkSaid\*") 'the link turned by another start meanwhile: the game starts from its own folder'
    Check ($null -eq $global:XiaohuStableHold) 'after the game the link is let go'
    [IO.File]::Delete((Join-Path $root 'turn.txt')); [IO.Directory]::Delete($link); Put $lc $lcWas
    # 10. The game's folder is another one: what was read ahead is not used for it.
    . (Join-Path $scripts 'launch-checks.ps1')
    . ([scriptblock]::Create($stand))
    $ps = [PowerShell]::Create(); $null = $ps.AddScript('@{ RamMB = [int64]5 }')
    $a = @{ Ps = $ps; Wait = $ps.BeginInvoke(); GameDir = 'E:\one'; CacheDir = 'E:\c' }
    Check ($null -eq (Receive-ReadingsAhead $a 'E:\two' 'E:\c')) 'readings for another folder are not taken'
    $ps = [PowerShell]::Create(); $null = $ps.AddScript('@{ RamMB = [int64]5 }')
    $a = @{ Ps = $ps; Wait = $ps.BeginInvoke(); GameDir = 'E:\one'; CacheDir = 'E:\c' }
    Check ((Receive-ReadingsAhead $a 'E:\one' 'E:\c').RamMB -eq 5) 'readings for this folder are'
    $ps = [PowerShell]::Create(); $null = $ps.AddScript('throw "no"')
    $a = @{ Ps = $ps; Wait = $ps.BeginInvoke(); GameDir = 'E:\one'; CacheDir = 'E:\c' }
    Check ($null -eq (Receive-ReadingsAhead $a 'E:\one' 'E:\c') -and $null -eq (Receive-ReadingsAhead $null 'a' 'b')) 'readings that failed, and none at all: read again'

    # ---- The shader status of the window ----
    Reset-Env
    $env:LOCALAPPDATA = $local
    $st = @{ PipelinesDir = $pipes; Ram16 = $false; Stamp = ''; V3Blobs = 8600; DriverStamp = 'd' * 64 }
    $new = { $st.Stamp = Get-ShaderStatusStamp $box $file $exe $false $st; $st.Stamp }
    $still = { Test-ShaderStatusFresh $st $box $file $exe }
    Check ((& $new) -cmatch '^[0-9a-f]{64}$' -and (& $still)) 'shader status: holds while nothing changes'
    Put (Join-Path $box 'VERSION') '3.8.2'; Check (-not (& $still)) 'shader status: an update ends it'
    $null = & $new; Touch $exe; Check (-not (& $still)) 'shader status: a changed program ends it'
    $null = & $new; Put $driverFile 'card|613.00'; Check (-not (& $still)) 'shader status: a driver update ends it'
    $null = & $new; Put $file 'VICTORY_HW_RT=1'; Check (-not (& $still)) 'shader status: a changed setting ends it'
    $null = & $new; Touch (Join-Path $title 'settings.ini'); Check (-not (& $still)) 'shader status: a choice saved in the game ends it'
    $null = & $new; Put (Join-Path $pipes 'prebuild-state.txt') ''; Check (-not (& $still)) 'shader status: a damaged prebuild-state.txt ends it'
    $null = & $new; $st.Ram16 = $true; Check (-not (& $still)) 'shader status: the 16 GB profile is another status'; $st.Ram16 = $false
    $st.Stamp = 'x'; Check (-not (& $still)) 'shader status: a damaged stamp proves nothing'
    $st.Stamp = ''; Check (-not (& $still) -and -not (Test-ShaderStatusFresh $null $box $file $exe)) 'shader status: no stamp proves nothing'
    $st.DriverStamp = ''; Check ((& $new) -ceq '') 'shader status: victory.exe could not read the card: no stamp'; $st.DriverStamp = 'd' * 64
    $st.V3Blobs = 0; Check ((& $new) -ceq '') 'shader status: victory.exe counted no compiled pipelines: no stamp'; $st.V3Blobs = 8600
    $null = & $new; Put (Join-Path $pipes ($store.Replace('863-', '864-') + '\blobs-0.pak')); Check (-not (& $still)) 'shader status: a store of another driver beside it ends it'
    foreach ($d in [IO.Directory]::GetDirectories($pipes)) { [IO.Directory]::Delete($d, $true) }
    $st.Stamp = 'a' * 64
    Check (-not (& $still) -and (& $new) -ceq '') 'shader status: the compiled pipelines deleted: ended, and no stamp'
    Put (Join-Path $pipes 'blobs\blobs-0.pak'); Check ((& $new) -and (& $still)) 'shader status: the store of a version before 7 Dec counts too'
    [IO.Directory]::Delete((Join-Path $pipes 'blobs'), $true); Put (Join-Path $pipes "$store\blobs-0.pak"); [IO.File]::Delete((Join-Path $pipes 'prebuild-state.txt'))
    Check ((& $new) -ceq '') 'shader status: nothing built yet (first click ever), no stamp'
    # The status itself: stamped only with the switch, and not where the settings changed while victory.exe was asked.
    Put (Join-Path $pipes 'prebuild-state.txt') 'scope=used'
    $script:during = { }
    function Get-ShaderKey { & $script:during; @{ Ok = $true; Hash = ('a' * 64); Short = 'aaaaaaaa'; PipelinesDir = $pipes; Error = ''; LegacyHits = 0; V3Blobs = 1; V3Listed = 1; WarmCount = 1; ListedTotal = 1; CommonTarget = 1; DriverStamp = 'd' * 64; DriverChanged = $false; PrebuildScope = 'used'; CacheFreeMB = 1; DriverCacheFreeMB = 1 } }
    Check ((Get-ShaderCacheStatus -Repo $box -SettingsFile $file -VictoryExe $exe).Stamp -ceq '') 'a status read with the switch off carries no stamp'
    $env:XIAOHU_LAUNCH_FAST = '1'
    $s = Get-ShaderCacheStatus -Repo $box -SettingsFile $file -VictoryExe $exe
    Check ((Test-ShaderStatusFresh $s $box $file $exe)) 'a status read with the switch on holds'
    $script:during = { Put $file 'VICTORY_HW_RT=0 ' }
    Check ((Get-ShaderCacheStatus -Repo $box -SettingsFile $file -VictoryExe $exe).Stamp -ceq '') 'a setting that changes while victory.exe is asked leaves no stamp'

    # ---- What is decided from it ----
    $used = @{ PrebuildScope = 'used'; DriverChanged = $false; V3Listed = 1; ListedTotal = 83604; WarmCount = 6545; CommonTarget = 6545; DriverStamp = 'd' * 64 }
    $with = { param($h) $c = $used.Clone(); foreach ($k in $h.Keys) { $c[$k] = $h[$k] }; $c }
    $d = Resolve-PrebuildDecision $used 'ask' $true
    Check ($d.Action -eq 'launch' -and $d.Choice -eq 'common' -and -not $d.ShowChoice) 'decision: common shaders built and proven: start'
    Check ((Resolve-PrebuildDecision $used 'ask' $false).Action -eq 'prompt') 'decision: the same without proof: the question, as before'
    Check ((Resolve-PrebuildDecision (& $with @{ PrebuildScope = 'none' }) 'ask' $true).Action -eq 'prompt') 'decision: after an update that changed the shaders: the question'
    Check ((Resolve-PrebuildDecision (& $with @{ DriverChanged = $true }) 'ask' $true).Action -eq 'prompt') 'decision: after a driver update: the question'
    Check ((Resolve-PrebuildDecision (& $with @{ V3Listed = 0 }) 'ask' $true).Action -eq 'prompt') 'decision: no list of pipelines: the question'
    Check ((Resolve-PrebuildDecision (& $with @{ DriverStamp = '' }) 'ask' $true).Action -eq 'prompt') 'decision: victory.exe could not read the card: the question'
    Check ((Resolve-PrebuildDecision $null 'ask' $true).Action -eq 'prompt') 'decision: no status (first click ever): the question'
    Check ((Resolve-PrebuildDecision $used 'all' $true).Action -eq 'build_all') 'decision: a player who chose all shaders still gets them'
    # The real readers of this PC answer, or say that they cannot.
    . (Join-Path $scripts 'launch-checks.ps1')
    Check ((Get-DisplayDriverId) -ceq (Get-DisplayDriverId)) 'the display driver''s identity is the same twice'
    Check ((Get-NvidiaProfileId (Join-Path $root 'none')) -ceq '' -and (Get-NvidiaHeapStamp $exe $box 12282 (Join-Path $root 'none')) -ceq '') 'no NVIDIA profile files: no stamp'
} finally {
    Reset-Env
    if (Test-Path -LiteralPath (Join-Path $local 'victory-run')) { [IO.Directory]::Delete((Join-Path $local 'victory-run'), $false) }
    foreach ($k in $before.Keys) { [Environment]::SetEnvironmentVariable($k, $before[$k]) }
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue }
}
if ($fails) { Write-Host "$fails check(s) failed"; exit 1 }
Write-Host 'all checks passed'
exit 0
