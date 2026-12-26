# Test of TEST-FOR-US.cmd (scripts\tester.ps1) with a made-up PC, a made-up game and made-up answers.
#   pwsh -NoProfile -File scripts\tests\tester.ps1 [-Work <folder>] [-Keep]       (powershell 5.1 too)
# Nothing of the real game, the real settings or %LOCALAPPDATA% is touched: a copy of the scripts runs in a folder named
# "Xiaohu (1)" under -Work (default: E:\vt\tmp if present, else $env:TEMP), with LOCALAPPDATA and TEMP beside it. The
# made-up game is a copy of cmd.exe that ends with the code it is told; no program is named victory.
param([string]$Work = '', [switch]$Keep)
$ErrorActionPreference = 'Stop'
$source = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
if (-not $Work) { $Work = if (Test-Path -LiteralPath 'E:\vt\tmp' -PathType Container) { 'E:\vt\tmp' } else { $env:TEMP } }
$root = Join-Path $Work ("tester-test-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 6)))
$repo = Join-Path $root 'Xiaohu (1)'
$hook = Join-Path $root 'hook'
$game = Join-Path $root 'Game [of] Sam'
$local = Join-Path $root 'local'
$settings = Join-Path $repo 'victory-settings.txt'
$ini = Join-Path $local 'victory\data\7952987A\settings.ini'   # the game's own settings, the F1 menu writes there too
$shell = (Get-Process -Id $PID).Path
$utf8 = New-Object Text.UTF8Encoding($false)
$fails = 0
function Check([bool]$Ok, [string]$What) {
    if ($Ok) { Write-Host "ok   $What" } else { Write-Host "FAIL $What"; $script:fails++ }
}
function Put([string]$Path, [string]$Text) { [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Path)); [IO.File]::WriteAllText($Path, $Text, $utf8) }
function Get-Zip { return @(Get-ChildItem -LiteralPath $repo -Filter 'Xiaohu-test-*.zip' | Sort-Object Name | ForEach-Object { $_.FullName }) }
function Read-Zip([string]$Path) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $h = @{}
    $z = [IO.Compression.ZipFile]::OpenRead($Path)
    try { foreach ($e in $z.Entries) { $r = New-Object IO.StreamReader($e.Open()); try { $h[$e.FullName.Replace('\', '/')] = $r.ReadToEnd() } finally { $r.Dispose() } } } finally { $z.Dispose() }
    return $h
}
# The settings file as the game must leave it: bytes and time.
function Get-SettingsMark { if ([IO.File]::Exists($settings)) { return "$([BitConverter]::ToString([IO.File]::ReadAllBytes($settings))) $([IO.File]::GetLastWriteTimeUtc($settings).Ticks)" }; return 'none' }

$pcs = @{
    amd    = @{ CardName = 'AMD Radeon RX 9060 XT'; Card = 'amd'; CardMB = 16304; Driver = '32.0.1'; RamGB = 31.1; CpuName = 'Made-up processor'; Cpu = 'amd'; FastCores = 8; SlowCores = 0; FastHalves = $true; Threads = 16; Width = 3440; Height = 1440; Hz = 165; Window = $true; Windows = '10.0'; FrameGen = 2; GameDir = $game }
    arc    = @{ CardName = 'Intel(R) Arc(TM) B580 Graphics'; Card = 'intel'; CardMB = 12200; RamGB = 31; Cpu = 'amd'; FastCores = 6; SlowCores = 0; Width = 3440; Height = 1440; Window = $true; FrameGen = 2; GameDir = $game }
    rtx50  = @{ CardName = 'NVIDIA GeForce RTX 5080'; Card = 'nvidia'; CardMB = 16303; RamGB = 31; Cpu = 'intel'; FastCores = 6; SlowCores = 4; FastHalves = $true; Width = 3840; Height = 2160; Window = $true; FrameGen = 4; GameDir = $game }
    small  = @{ CardName = 'NVIDIA GeForce RTX 5060'; Card = 'nvidia'; CardMB = 8151; RamGB = 15.8; Cpu = 'amd'; FastCores = 6; SlowCores = 0; Width = 1920; Height = 1080; Window = $true; FrameGen = 2; GameDir = $game }
    wide   = @{ CardName = 'NVIDIA GeForce RTX 4070'; Card = 'nvidia'; CardMB = 12282; RamGB = 31; Cpu = 'intel'; FastCores = 8; SlowCores = 8; FastHalves = $true; Width = 2560; Height = 1440; Window = $true; FrameGen = 2; GameDir = $game }
    ours   = @{ CardName = 'NVIDIA GeForce RTX 4070'; Card = 'nvidia'; CardMB = 12282; RamGB = 31; Cpu = 'amd'; FastCores = 8; SlowCores = 0; FastHalves = $true; Width = 3440; Height = 1440; Window = $true; FrameGen = 2; GameDir = $game }
}
function Set-Pc([string]$Name) { Put (Join-Path $hook 'pc.json') (ConvertTo-Json $pcs[$Name]) }
# What the made-up game does in its next starts: quit, crash, nostart, wait (until it is stopped), save (F1 menu).
function Set-Plan([string[]]$Plan) { Put (Join-Path $hook 'plan.txt') ($Plan -join "`n"); foreach ($f in 'seen.txt', 'waiting.txt') { [IO.File]::Delete((Join-Path $hook $f)) } }
function Get-Seen { $p = Join-Path $hook 'seen.txt'; if ([IO.File]::Exists($p)) { return @([IO.File]::ReadAllLines($p) | ForEach-Object { ConvertFrom-Json $_ }) }; return @() }

function New-Tester([string[]]$Answers, [switch]$ByCmd) {
    $psi = New-Object Diagnostics.ProcessStartInfo
    if ($ByCmd) { $psi.FileName = $env:ComSpec; $psi.Arguments = "/d /c `"`"$(Join-Path $repo 'TEST-FOR-US.cmd')`"`"" }
    else { $psi.FileName = $shell; $psi.Arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$(Join-Path $repo 'scripts\tester.ps1')`"" }
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    # With a made-up profile PowerShell 5.1 writes its module list into the folder it was started in.
    $psi.WorkingDirectory = $root
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $keep = @{}
    $set = @{ XIAOHU_HOME = ''; VICTORY_HOME = ''; LOCALAPPDATA = $local; TEMP = (Join-Path $root 'temp'); TMP = (Join-Path $root 'temp'); XIAOHU_TESTER_HOOK = $hook; XIAOHU_REPLACE_AMD_SET = 'from-before'; USERPROFILE = 'C:\Users\Sam Sample' }
    foreach ($k in $set.Keys) { $keep[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $set[$k]) }
    # (On a UTF-8 console PowerShell 5.1 puts a byte-order mark before the first answer.)
    try { $enc = [Console]::InputEncoding; [Console]::InputEncoding = New-Object Text.UTF8Encoding($false) } catch { $enc = $null }
    try { $p = [Diagnostics.Process]::Start($psi) } finally { if ($enc) { [Console]::InputEncoding = $enc };  foreach ($k in $keep.Keys) { if ($keep[$k]) { [Environment]::SetEnvironmentVariable($k, $keep[$k]) } else { [Environment]::SetEnvironmentVariable($k, [NullString]::Value) } } }
    $bytes = [Text.Encoding]::ASCII.GetBytes((($Answers -join "`r`n") + "`r`n"))
    $p.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
    $p.StandardInput.Close()
    return @{ P = $p; Out = $p.StandardOutput.ReadToEndAsync(); Err = $p.StandardError.ReadToEndAsync() }
}
function Wait-Tester($T) {
    if (-not $T.P.WaitForExit(240000)) { & taskkill.exe /T /F /PID $T.P.Id | Out-Null; throw "the tester did not end. It said:`n$($T.Out.Result)" }
    return @{ Code = $T.P.ExitCode; Text = ($T.Out.Result -replace "`r", ''); Err = $T.Err.Result }
}
function Invoke-Tester([string[]]$Answers, [switch]$ByCmd) { return Wait-Tester (New-Tester $Answers -ByCmd:$ByCmd) }
function Clear-Results { foreach ($d in (Join-Path $repo 'tester-results'), (Join-Path $local 'victory')) { if ([IO.Directory]::Exists($d)) { [IO.Directory]::Delete($d, $true) } }; foreach ($z in Get-Zip) { [IO.File]::Delete($z) }; [IO.File]::Delete((Join-Path $hook 'full.txt')) }
# Starts the tester, waits until the made-up game runs, and takes both away as a closed window or a power cut does.
function Stop-InTheMiddle([string[]]$Answers) {
    $t = New-Tester $Answers
    for ($i = 0; $i -lt 600 -and -not [IO.File]::Exists((Join-Path $hook 'waiting.txt')); $i++) { Start-Sleep -Milliseconds 100 }
    & taskkill.exe /T /F /PID $t.P.Id | Out-Null
    [void]$t.P.WaitForExit(10000)
}
function Test-Clean([string]$What) {
    $left = @(Get-ChildItem -LiteralPath $repo -Recurse -File | Where-Object { $_.Name -like '*.part' -or $_.Name -in 'your-settings.txt', 'you-had-no-settings-file.txt', 'settings-of-the-test.txt', 'state.json', 'your-settings.ini', 'open.lock' })
    Check ($left.Count -eq 0 -and @(Get-ChildItem -LiteralPath $game -Directory).Count -eq 0) "$What`: nothing is left behind $($left.Name -join ' ')"
}

try {
    foreach ($d in $hook, $game, $local, (Join-Path $root 'temp'), (Join-Path $repo 'scripts')) { [void][IO.Directory]::CreateDirectory($d) }
    Copy-Item -LiteralPath (Join-Path $source 'TEST-FOR-US.cmd') -Destination $repo
    foreach ($f in 'tester.ps1', 'tester-tests.psd1', 'launch-checks.ps1', 'report.ps1') { Copy-Item -LiteralPath (Join-Path $source "scripts\$f") -Destination (Join-Path $repo 'scripts') }
    Put (Join-Path $repo 'VERSION') "9.9.9`n"
    Put (Join-Path $repo '.xiaohu-root') 'marker'
    Put (Join-Path $repo 'target\shader-replace\portable\made-up.dxil') 'x'
    $known = 'XIAOHU_REPLACE_AMD_SET XIAOHU_CARD_TIMES XIAOHU_FIRST_START XIAOHU_PIPELINE_CACHE_DIR XIAOHU_FG_EVEN_SHOW XIAOHU_FG_EVEN_SHOW_MULTI XIAOHU_HYBRID_POOL_ROOM XIAOHU_UPLOAD_HEAP_AHEAD'
    $exe = Join-Path $repo 'target\release\victory.exe'   # read for the switches it knows, never run
    Put $exe "MZ made up $known XIAOHU_FLIP_COVER_EQUAL"
    Copy-Item -LiteralPath $env:ComSpec -Destination (Join-Path $hook 'made-up-game.exe')
    Put (Join-Path $hook 'noreport.txt') ''
    Put (Join-Path $hook 'play.ps1') @'
# Stands in for play-gta6-framegen.ps1: writes down what the game would get, makes its logs, runs the made-up game.
param([string]$Mode = '', [switch]$Ram16)
$plan = Join-Path $PSScriptRoot 'plan.txt'
$all = @([IO.File]::ReadAllLines($plan)); $do = $all[0]
[IO.File]::WriteAllText($plan, (@($all | Select-Object -Skip 1) -join "`n"))
$repo = (Get-Location).ProviderPath
$file = Join-Path $repo 'victory-settings.txt'
$fresh = "$env:XIAOHU_PIPELINE_CACHE_DIR"
$seen = [ordered]@{ plan = $do; mode = $(if ($Ram16) { '16' } else { $Mode }); amd = "$env:XIAOHU_REPLACE_AMD_SET"; times = "$env:XIAOHU_CARD_TIMES"; first = "$env:XIAOHU_FIRST_START"; even = "$env:XIAOHU_FG_EVEN_SHOW"
    multi = "$env:XIAOHU_FG_EVEN_SHOW_MULTI"; upload = "$env:XIAOHU_UPLOAD_HEAP_AHEAD"; fresh = $fresh; freshThere = [bool]($fresh -and [IO.Directory]::Exists($fresh)); freshEmpty = [bool]($fresh -and @([IO.Directory]::GetFileSystemEntries($fresh)).Count -eq 0)
    settings = $(if ([IO.File]::Exists($file)) { [IO.File]::ReadAllText($file) } else { 'none' }) }
[IO.File]::AppendAllText((Join-Path $PSScriptRoot 'seen.txt'), (ConvertTo-Json $seen -Compress) + "`n")
if ($do -eq 'nostart') { Write-Output 'XIAOHU_SECRET_SWITCH=1'; Write-Output 'Save backup check failed.'; exit 1 }
if ($fresh) { [IO.File]::WriteAllText((Join-Path $fresh 'compiling.txt'), 'pipeline 1234'); [void][IO.Directory]::CreateDirectory((Join-Path $fresh 'blobs')); [IO.File]::WriteAllText((Join-Path $fresh 'blobs\a.bin'), 'x') }
$logs = Join-Path $env:LOCALAPPDATA 'victory\logs'
[void][IO.Directory]::CreateDirectory($logs)
$stamp = (Get-Date).ToString('yyyyMMdd-HHmmss-fff')
$own = @("2026-12-24T01:02:03.000001Z  INFO xiaohu_gpu: started do=$do", '2026-12-24T01:02:03.000002Z  INFO xiaohu: opened C:\Users\Sam Sample\Documents\Secret Folder\a.sav',
    "2026-12-24T01:02:03.000004Z  INFO xiaohu_hle::modules::wasapi: audio: WASAPI endpoint opened name=Headphones (Kim's AirPods) flow=0 role=0",
    "2026-12-24T01:02:03.000003Z  INFO xiaohu: user $env:USERNAME says hello to sam@example.com", '2026-12-24T01:02:03.000004Z  INFO xiaohu_gpu: frame ms=16.6 no slash here')
[IO.File]::WriteAllLines((Join-Path $logs "xiaohu-v3-$($stamp)1.log"), [string[]]$own)
[IO.File]::WriteAllLines((Join-Path $logs "victory-nvidia-$($stamp)2.log"), [string[]](@("# xiaohu=v9 exe=victory.exe switches: X='D:\Private\x'") + @($own | ForEach-Object { "$([char]27)[2m$_$([char]27)[0m" })))
[IO.File]::AppendAllText((Join-Path $logs 'launcher-leftover.log'), "2026-12-24T01:02:03.000Z decision=none`n")
[IO.File]::WriteAllText((Join-Path $repo 'xiaohu-v3-logs-1.zip'), 'the launcher''s own bundle')
if ($do -eq 'save') {
    [IO.File]::WriteAllText($file, "VICTORY_MENU_FPS=30`n")
    $ini = Join-Path $env:LOCALAPPDATA 'victory\data\7952987A\settings.ini'
    if ([IO.File]::Exists($ini)) { [IO.File]::WriteAllText($ini, "even_frames = on`n") }
}
Write-Output $(if ($do -eq 'nosaves') { 'Saves NOT backed up this time (There is not enough space on the disk.). Starting anyway.' } else { 'Saves backed up and checked: D:\x (3 files)' })
if ($do -eq 'wait') { [IO.File]::WriteAllText((Join-Path $PSScriptRoot 'waiting.txt'), 'x'); Start-Sleep -Seconds 120 }
& (Join-Path $PSScriptRoot 'made-up-game.exe') /d /c "exit $(if ($do -eq 'crash') { -1073741819 } else { 0 })"
exit $LASTEXITCODE
'@

    # 1. By TEST-FOR-US.cmd: a Radeon PC, both tests; crashes; the settings name two of the switches.
    $mine = "# my own notes`r`nVICTORY_REPLACE_AMD_SET=0`r`nVICTORY_MENU_FPS=60`r`n  XIAOHU_FIRST_START = 1`r`nXIAOHU_HDR=1"
    Put $settings $mine
    [IO.File]::SetLastWriteTimeUtc($settings, [datetime]'2026-01-02T03:04:05Z')
    $mark = Get-SettingsMark
    Set-Pc 'amd'
    Set-Plan @('quit', 'crash', 'crash', 'quit', 'quit')
    # mode, both; test 1: start 1 (go, 3 answers), start 2 (go, crash 1, 3 answers, go on);
    # test 2: start 1 (step done, go, crash 1, again, go, 3 answers), start 2 (step left out, go, 3 answers).
    $r = Invoke-Tester @('', '', '', '2', '', '4', '', '1', '3', 'black boxes near C:\Users\Sam Sample\x', '1', '', '', '', '1', '', '', '1', '', '2', 's', '', '2', '', '3') -ByCmd
    $seen = @(Get-Seen)
    if ($r.Err.Trim()) { Write-Host $r.Err }
    Check ($r.Code -eq 0 -and $r.Text -match 'All done') "cmd in 'Xiaohu (1)': goes through to the end (code $($r.Code))"
    Check ($seen.Count -eq 5) "five starts ($($seen.Count))"
    Check ((Get-SettingsMark) -ceq $mark) 'the settings file is the same to the byte and to its time'
    Check (@($seen | Where-Object { $_.settings -match 'REPLACE_AMD_SET|FIRST_START' -or $_.settings -notmatch 'VICTORY_MENU_FPS=60' -or $_.settings -notmatch 'XIAOHU_HDR=1' }).Count -eq 0) 'the game got the settings without the tests'' switches'
    Check (("$($seen[0].amd)$($seen[1].amd)") -eq 'safe' -and $seen[0].amd -ne $seen[1].amd) 'one start with and one without, and the variable from before is gone'
    Check ($seen[0].times -eq 'full' -and $seen[1].times -eq 'full' -and -not $seen[2].times) 'both starts of the first test have the card''s times'
    Check ($seen[2].first -eq $seen[3].first -and "$($seen[3].first)$($seen[4].first)" -eq '1') 'the start after a crash is the same start again'
    Check ($seen[2].fresh -and $seen[2].fresh -eq $seen[3].fresh -and $seen[4].fresh -and $seen[4].fresh -ne $seen[2].fresh -and $seen[2].freshEmpty -and -not $seen[3].freshEmpty -and $seen[4].freshEmpty) 'an empty shader folder for each start, kept for its second try'
    Check (-not $r.Text.Contains('WITH') -and $r.Text -notmatch 'XIAOHU_|VICTORY_') 'the screen does not say which start is which'
    Check (@(Get-ChildItem -LiteralPath $repo -Filter 'xiaohu-v3-logs-*.zip').Count -eq 0) 'the launcher''s own bundle is gone'
    $z = @(Get-Zip)
    Check ($z.Count -eq 1 -and $r.Text.Contains($z[0])) 'one zip, and the screen says where'
    $in = Read-Zip $z[0]
    $text = ($in.Values -join "`n")
    Check ($in.ContainsKey('answers.txt') -and $in.ContainsKey('pc.txt') -and @($in.Keys | Where-Object { $_ -like 'logs/*.log' -and $_ -notlike '*-window*' }).Count -eq 5) "answers, PC and five logs in the zip: $($in.Keys -join ', ')"
    Check ([IO.File]::Exists((Join-Path $local 'victory\logs\launcher-leftover.log')) -and $text -notmatch 'decision=none') 'the launcher''s own log is not taken for a run''s'
    Check ($in['answers.txt'] -match 'crash or freeze' -and $in['answers.txt'] -match 'anything wrong: black boxes' -and $in['answers.txt'] -match 'which was better: the first start' -and $in['answers.txt'] -match 'step before the start: left out') 'the answers are in it'
    $order = @([regex]::Matches($in['answers.txt'], 'start (\d), (WITHOUT|WITH)') | ForEach-Object { $_.Groups[2].Value })
    Check ($order.Count -eq 4 -and ($order[0] -eq 'WITH') -eq ($seen[0].amd -eq 'safe') -and ($order[2] -eq 'WITH') -eq ($seen[2].first -eq '1')) "the zip says which start had it ($($order -join ' '))"
    Check ($text -notmatch 'Sam Sample|Secret Folder|Private|sam@example|Game \[of\]|AirPods' -and $text -notmatch "(?<![A-Za-z0-9])$([regex]::Escape($env:USERNAME))(?![A-Za-z0-9])") 'no name and no path in the zip'
    Check ($text -match 'frame ms=16.6 no slash here' -and $text -notmatch "\x1b") 'the rest of the logs is whole, without colour marks'
    Check (@($in.Keys | Where-Object { $_ -like '*compiling.txt' }).Count -ge 1) 'the compiler''s own list is in it'
    Test-Clean 'after a whole run'

    # 2. The same PC again: done.
    $r = Invoke-Tester @('')
    Check ($r.Code -eq 0 -and $r.Text -match 'You have done all the tests') 'a second time it says that all is done'
    Clear-Results

    # 3. Which PC is offered what.
    $offers = @{
        amd = 'Radeon cards.*first start on Radeon'; arc = 'first start on Intel'; rtx50 = '3x and more.*fast and slow cores'
        small = 'generation, 2x.*less memory'; wide = '16:9 monitors'
    }
    foreach ($k in $offers.Keys) {
        Set-Pc $k; Set-Plan @()
        $r = Invoke-Tester @('', 'q')
        Check (($r.Text -replace "`n", ' ') -match $offers[$k] -and $r.Code -eq 0 -and @(Get-Seen).Count -eq 0) "offered on '$k', and Q starts nothing"
    }
    Set-Pc 'ours'; $r = Invoke-Tester @('', 'q')
    Check ($r.Text -match 'no test for a PC like yours') 'a PC no row fits is told so'
    Put $exe "MZ made up $known"
    Set-Pc 'wide'; $r = Invoke-Tester @('', 'q')
    Check ($r.Text -match 'no test for a PC like yours') 'a test whose switch the program does not know is left out'
    Test-Clean 'after looking only'

    # 4. The window is closed in the middle of a start.
    Set-Pc 'small'
    Set-Plan @('wait', 'quit', 'quit')
    $t = New-Tester @('', '1', '')
    for ($i = 0; $i -lt 600 -and -not [IO.File]::Exists((Join-Path $hook 'waiting.txt')); $i++) { Start-Sleep -Milliseconds 100 }
    & taskkill.exe /T /F /PID $t.P.Id | Out-Null
    [void]$t.P.WaitForExit(10000)
    Check ([IO.File]::Exists($settings) -and (Get-SettingsMark) -cne $mark) 'closed in the middle: a usable settings file is there'
    # 1 = I closed it; go on; both starts.
    $r = Invoke-Tester @('1', '', '', '1', '', '2', '', '2', '', '3')
    $seen = @(Get-Seen)
    Check ((Get-SettingsMark) -ceq $mark -and $r.Text -match 'settings are in order again') 'the next start puts the settings back first'
    Check ($r.Code -eq 0 -and $seen.Count -eq 3 -and $seen[0].even -eq $seen[1].even -and $seen[1].even -ne $seen[2].even) 'it goes on where it stopped, with the same start again'
    Check (@(Get-Zip).Count -eq 1) 'and makes the zip'
    Test-Clean 'after a closed window'
    Clear-Results

    # 5. Closed again, and the player saved other settings before coming back: they choose.
    Set-Plan @('wait')
    $t = New-Tester @('', '1', '')
    for ($i = 0; $i -lt 600 -and -not [IO.File]::Exists((Join-Path $hook 'waiting.txt')); $i++) { Start-Sleep -Milliseconds 100 }
    & taskkill.exe /T /F /PID $t.P.Id | Out-Null
    [void]$t.P.WaitForExit(10000)
    Put $settings "VICTORY_MENU_FPS=40`n"
    # 2 = as they are now; 2 = it froze, 3 answers, go on = Q; the zip.
    $r = Invoke-Tester @('2', '2', '4', 'frozen', '4', 'q')
    Check ([IO.File]::ReadAllText($settings) -ceq "VICTORY_MENU_FPS=40`n" -and @(Get-ChildItem -LiteralPath (Join-Path $repo 'tester-results') -Filter 'your-other-settings-*.txt' | Where-Object { [IO.File]::ReadAllText($_.FullName) -ceq $mine }).Count -eq 1) 'later settings are kept when the player wants that, the old ones too'
    $z = @(Get-Zip)
    Check ($z.Count -eq 1 -and (Read-Zip $z[0])['answers.txt'] -match 'crash or freeze[\s\S]*anything wrong: frozen') 'a freeze that took the window along is in the zip'
    Test-Clean 'after a freeze'
    Clear-Results

    # 6. A full drive: at the copy of the settings, at the logs and at the zip.
    Put $settings $mine; $mark = Get-SettingsMark
    Set-Plan @('quit', 'quit')
    Put (Join-Path $hook 'full.txt') '3'
    # State and copy fail (state, copy, copy); room made each time.
    $r = Invoke-Tester @('', '1', '', '', '', '', '1', '', '2', '', '1', '', '2')
    Check ($r.Text -match 'is full' -and $r.Code -eq 0 -and @(Get-Seen).Count -eq 2 -and @(Get-Zip).Count -eq 1) 'a full drive before the start: asks for room and goes on'
    Check ((Get-SettingsMark) -ceq $mark) 'a full drive leaves the settings alone'
    Clear-Results
    Set-Plan @('quit', 'quit')
    Put (Join-Path $hook 'full.txt') '100000'
    $r = Invoke-Tester @('', '1', '', 's')
    Check (@(Get-Seen).Count -eq 0 -and (Get-SettingsMark) -ceq $mark -and $r.Text -match 'nothing to send') 'a drive that stays full: no start, nothing changed'
    Clear-Results
    # Full from the second start's log on: the zip waits, the answers stay, a later start makes it.
    Set-Plan @('quit', 'wait')
    $t = New-Tester @('', '1', '', '1', '', '2', '', '1', '', '1', 's', 's')
    for ($i = 0; $i -lt 900 -and -not [IO.File]::Exists((Join-Path $hook 'waiting.txt')); $i++) { Start-Sleep -Milliseconds 100 }
    Put (Join-Path $hook 'full.txt') '100000'
    foreach ($c in @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($t.P.Id)" | Where-Object { $_.CommandLine -like '*play.ps1*' })) { & taskkill.exe /T /F /PID $c.ProcessId | Out-Null }
    $r = Wait-Tester $t
    Check ($r.Code -eq 1 -and @(Get-Zip).Count -eq 0 -and $r.Text -match 'zip could not be made' -and (Get-SettingsMark) -ceq $mark) 'a full drive at the zip: says so, settings are back'
    [IO.File]::Delete((Join-Path $hook 'full.txt'))
    Set-Plan @('quit')
    $r = Invoke-Tester @('1', 'z')
    Check (@(Get-Zip).Count -eq 1 -and $r.Code -eq 0) 'when there is room again, Z makes the zip'
    Test-Clean 'after a full drive'
    Clear-Results

    # 7. No settings file before, one saved in the F1 menu during the test; a game that does not start; stopping early.
    [IO.File]::Delete($settings)
    Set-Plan @('nostart', 'save', 'quit')
    $r = Invoke-Tester @('', '1', '', '', '', '1', '', '2', 'q')
    $seen = @(Get-Seen)
    Check ($seen.Count -eq 2 -and $r.Text -match 'did not start' -and $r.Text -match 'Save backup check failed' -and $r.Text -notmatch 'SECRET_SWITCH') 'a game that does not start: says why, tries again'
    Check ((Get-SettingsMark) -eq 'none') 'where there was no settings file, there is none'
    $z = @(Get-Zip)
    Check ($z.Count -eq 1 -and (Read-Zip $z[0])['answers.txt'] -match 'settings were changed in the game') 'stopping early still makes a zip'
    Test-Clean 'after stopping early'
    Clear-Results

    # 8. REPORT's report is in the zip too.
    [IO.File]::Delete((Join-Path $hook 'noreport.txt'))
    Set-Plan @('quit')
    $r = Invoke-Tester @('', '1', '', '1', '', '2', 'q')
    $z = @(Get-Zip)
    $in = if ($z.Count) { Read-Zip $z[0] } else { @{} }
    $rep = @($in.Keys | Where-Object { $_ -like 'reports/*' })
    Check ($rep.Count -eq 1 -and $in[$rep[0]].Length -gt 100 -and $in[$rep[0]] -notmatch 'Sam Sample') 'the report of the start is in the zip'

    Put (Join-Path $hook 'noreport.txt') ''
    Clear-Results

    # 9. Two windows: the second one touches nothing, above all not the settings under the first one's game.
    Put $settings $mine; $mark = Get-SettingsMark
    Set-Plan @('wait')
    $t = New-Tester @('', '1', '')
    for ($i = 0; $i -lt 600 -and -not [IO.File]::Exists((Join-Path $hook 'waiting.txt')); $i++) { Start-Sleep -Milliseconds 100 }
    $during = Get-SettingsMark
    $r = Invoke-Tester @('', '', '')
    Check ($r.Text -match 'open in another window' -and (Get-SettingsMark) -ceq $during -and $during -cne $mark) 'a second window says so and changes nothing'
    & taskkill.exe /T /F /PID $t.P.Id | Out-Null
    [void]$t.P.WaitForExit(10000)
    $r = Invoke-Tester @('1', 'n', '', 'q')
    Check ((Get-SettingsMark) -ceq $mark) 'the first one closed too: the settings are back'
    Test-Clean 'after two windows'
    Clear-Results

    # 10. A read-only settings file, and the F1 menu used during a start: both files come back, the changed ones are kept.
    Put $ini "display_mode = default`r`neven_frames = off`r`n"
    $iniWas = [IO.File]::ReadAllText($ini)
    [IO.File]::SetAttributes($settings, [IO.FileAttributes]::ReadOnly)
    Set-Plan @('save', 'nosaves')
    $r = Invoke-Tester @('', '1', '', '1', '', '2', '', '1', '', '1')
    $seen = @(Get-Seen)
    Check ((Get-SettingsMark) -ceq $mark -and ([IO.File]::GetAttributes($settings) -band [IO.FileAttributes]::ReadOnly) -and [IO.File]::ReadAllText($ini) -ceq $iniWas) 'a read-only file and the game''s own settings.ini are as before'
    Check ($r.Text -match 'settings were changed during this start' -and @(Get-ChildItem -LiteralPath (Join-Path $repo 'tester-results') -Filter 'your-other-settings-*').Count -eq 2) 'what was changed in the F1 menu is kept, and the player is told'
    Check ($r.Text -match 'could NOT be copied' -and (Read-Zip @(Get-Zip)[0])['answers.txt'] -match 'saves copied[\s\S]*saves NOT copied') 'saves that could not be copied are said, on the screen and in the zip'
    Check (("$($seen[0].even)$($seen[1].even)") -in '01', '10') 'the start without says so itself, so the menu''s saved choice does not count'
    [IO.File]::SetAttributes($settings, [IO.FileAttributes]::Normal)
    Test-Clean 'after a read-only file'
    Clear-Results

    # 11. The PC went off between two steps of putting the settings aside: moved away, nothing in their place yet.
    Set-Plan @('wait')
    Put $ini $iniWas
    Stop-InTheMiddle @('', '1', '')
    [IO.File]::Delete($settings); Put "$settings.part" 'half'
    [IO.File]::Move((Join-Path $repo 'tester-results\state.json'), (Join-Path $repo 'tester-results\state.json.part'))
    $r = Invoke-Tester @('1', 'n', '', 'q')
    Check ((Get-SettingsMark) -ceq $mark -and [IO.File]::ReadAllText($ini) -ceq $iniWas -and $r.Text -match 'Welcome back') 'no settings file at all after a power cut: it comes back'
    Test-Clean 'after a power cut'
    Clear-Results

    # 12. Closed in the middle of a test with shader folders: the half-full one is not used again. Then the game is updated.
    Set-Pc 'arc'
    Set-Plan @('wait')
    Stop-InTheMiddle @('', '', '')
    Check (@(Get-ChildItem -LiteralPath $game -Directory).Count -eq 1) 'closed in the middle: the shader folder is still there'
    Set-Plan @('wait')
    Stop-InTheMiddle @('1', '', '')
    $seen = @(Get-Seen)
    Check ($seen.Count -eq 1 -and $seen[0].freshEmpty) 'the start made again has an empty shader folder'
    Put (Join-Path $repo 'VERSION') "9.9.10`n"
    [void][IO.Directory]::CreateDirectory((Join-Path $game 'xiaohu-test-shaders-20200101-000000-1'))
    $r = Invoke-Tester @('')
    $z = @(Get-Zip)
    Check ($r.Code -eq 0 -and $r.Text -match 'game was updated' -and $z.Count -eq 1 -and (Read-Zip $z[0])['answers.txt'] -match '9\.9\.9,[\s\S]*then the game was updated') 'updated in between: the old test is packed, not thrown away'
    Check ((Get-SettingsMark) -ceq $mark) 'updated in between: the settings are back'
    $r = Invoke-Tester @('', 'q')
    Test-Clean 'after an update, and a shader folder nobody remembers'
    Put (Join-Path $repo 'VERSION') "9.9.9`n"
    Clear-Results

    # 13. Folder names: blanks, square brackets, a percent and an and sign, umlauts.
    $new = Join-Path $root "Xiaohu [x] $([char]0xFC)$([char]0xE4)$([char]0xDF) 100% & (2)"
    [IO.Directory]::Move($repo, $new)
    $repo = $new; $settings = Join-Path $repo 'victory-settings.txt'
    Set-Pc 'small'; Set-Plan @('quit', 'crash')
    $r = Invoke-Tester @('', '1', '', '1', '', '2', '', '', '', '', '4', '', '4', '') -ByCmd
    $z = @(Get-Zip)
    Check ($r.Code -eq 0 -and $z.Count -eq 1 -and (Get-SettingsMark) -ceq $mark) "a folder named '[x] umlauts 100% & (2)': a whole run, settings the same"
    Check ($z.Count -eq 1 -and (Read-Zip $z[0])['answers.txt'] -match 'ended with an error, no answer') 'a question left empty is no answer, not a crash'
    Test-Clean 'after the folder with the odd name'

    # 14. What REPORT knows of other programs: their sizes, not their names.
    $ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $source 'scripts\tester.ps1'), [ref]$null, [ref]$null)
    foreach ($fn in $ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Hide-Extra' }, $true)) { . ([scriptblock]::Create($fn.Extent.Text)) }
    $said = Hide-Extra 'Commit:    30.1 GB/32.0 GB used (1.9 GB free); largest now: victory 9.0 GB, Bank 2 Go 3.1 GB, chat 200 MB, cut of...; Windows event 2004: secret app 4.0 GB (at 12:00:01)'
    Check ($said -ceq 'Commit:    30.1 GB/32.0 GB used (1.9 GB free); largest now: victory 9.0 GB, a program 3.1 GB, a program 200 MB, a program; Windows event 2004: a program 4.0 GB (at 12:00:01)') "other programs keep their size and lose their name ($said)"

    # 14b. How many frames a saved choice comes to on this PC, as the launcher starts it.
    foreach ($fn in $ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -in 'Get-FrameGenTimes', 'Get-Setting' }, $true)) { . ([scriptblock]::Create($fn.Extent.Text)) }
    . (Join-Path $source 'scripts\launch-checks.ps1')
    $gtx = @{ CardName = 'NVIDIA GeForce GTX 1660'; Card = 'nvidia'; CardMB = 6144; Hz = 144 }
    $rx = @{ CardName = 'AMD Radeon RX 6600'; Card = 'amd'; CardMB = 8176; Hz = 144 }
    $rx60 = @{ CardName = 'AMD Radeon RX 6600'; Card = 'amd'; CardMB = 8176; Hz = 60 }
    $rtx = @{ CardName = 'NVIDIA GeForce RTX 4070'; Card = 'nvidia'; CardMB = 12282; Hz = 60 }
    $bad = @(foreach ($r in @(
        @('GTX 16, 3x', $gtx, @{ VICTORY_MENU_FRAMEGEN = '3' }, 2), @('GTX 16, 3x, switch on', $gtx, @{ VICTORY_MENU_FRAMEGEN = '3'; XIAOHU_FG_SAVED_X = '1' }, 3),
        @('GTX 16, 4x of MVFG, switch on', $gtx, @{ VICTORY_MENU_FRAMEGEN = '4'; VICTORY_MENU_FG_TYPE = 'mvfg'; XIAOHU_FG_SAVED_X = '1' }, 4),
        @('GTX 16, 3x of FSR', $gtx, @{ VICTORY_MENU_FRAMEGEN = '3'; VICTORY_MENU_FG_TYPE = 'fsr' }, 2), @('GTX 16, 2x', $gtx, @{ VICTORY_MENU_FRAMEGEN = '2' }, 2),
        @('GTX 16, nothing saved', $gtx, @{}, 0), @('RX, 4x, switch on', $rx, @{ VICTORY_MENU_FRAMEGEN = '4'; XIAOHU_FG_SAVED_X = '1' }, 4), @('RX, 4x, 60 Hz, switch on', $rx60, @{ VICTORY_MENU_FRAMEGEN = '4'; XIAOHU_FG_SAVED_X = '1' }, 2),
        @('RX, 4x', $rx, @{ VICTORY_MENU_FRAMEGEN = '4' }, 2), @('RTX, nothing saved', $rtx, @{}, 2), @('RTX, 3x', $rtx, @{ VICTORY_MENU_FRAMEGEN = '3' }, 3))) {
        $got = Get-FrameGenTimes $r[1] $r[2] '3'
        if ($got -ne $r[3]) { "$($r[0]): $got instead of $($r[3])" }
    })
    Check ($bad.Count -eq 0) "a saved frame generation is counted as the launcher starts it $($bad -join '; ')"

    # 15. The list itself: every row whole, simple words of the switches documented or named in the list's own notes.
    $table = Import-PowerShellDataFile -LiteralPath (Join-Path $source 'scripts\tester-tests.psd1')
    $bad = @($table.Tests | Where-Object { -not $_.Id -or $_.Id -notmatch '^[a-z0-9-]+$' -or -not $_.Title -or -not $_.Text -or -not $_.Env.Count -or -not $_.Who.Count -or -not $_.Minutes })
    Check ($bad.Count -eq 0 -and @($table.Tests.Id | Select-Object -Unique).Count -eq $table.Tests.Count) 'every row of the list has its parts, and an Id of its own'
    $said = @($table.Tests | ForEach-Object { $_.Title; $_.Text; $_.Risk; $_.Before; $_.Steps }) -join ' '
    Check ($said -notmatch 'XIAOHU_|VICTORY_') 'no text for the player names a switch'
    foreach ($f in 'TEST-FOR-US.cmd', 'scripts\tester.ps1', 'scripts\tester-tests.psd1', 'scripts\tests\tester.ps1') {
        Check ([IO.File]::ReadAllText((Join-Path $source $f)) -notmatch '[^\x00-\x7f]') "$f is ASCII"
    }
}
finally {
    if ($Keep) { Write-Host "kept: $root" }
    else { for ($i = 0; $i -lt 20; $i++) { try { [IO.Directory]::Delete($root, $true); break } catch { Start-Sleep -Milliseconds 250 } } }
}
if ($fails) { Write-Host "tester: $fails FAILED"; exit 1 }
Write-Host 'tester: ok'
exit 0
